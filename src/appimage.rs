//! AppImage helpers: recognising AppImage files, finding them, and finding their launchers.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use gtk::glib;

/// True if `path` is a regular file that really is an AppImage: an ELF program with the
/// AppImage signature ("AI" + type 1 or 2 at byte 8), or an ELF program named *.AppImage
/// (some older AppImages lack the signature).
pub fn is_appimage(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let mut header = [0u8; 11];
    let Ok(mut file) = fs::File::open(path) else { return false };
    if file.read_exact(&mut header).is_err() || &header[..4] != b"\x7fELF" {
        return false;
    }
    let signed = &header[8..11] == b"AI\x02" || &header[8..11] == b"AI\x01";
    signed || has_appimage_extension(path)
}

fn has_appimage_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("appimage"))
}

/// AppImage files sitting in the usual folders, whether or not they have a launcher.
pub fn find_loose() -> Vec<PathBuf> {
    let home = glib::home_dir();
    let mut dirs: Vec<PathBuf> = ["Applications", "AppImages", "Apps", ".local/bin", "bin"]
        .iter()
        .map(|d| home.join(d))
        .collect();
    for special in [glib::UserDirectory::Downloads, glib::UserDirectory::Desktop] {
        if let Some(dir) = glib::user_special_dir(special) {
            dirs.push(dir);
        }
    }
    // /opt/Foo.AppImage and /opt/foo/Foo.AppImage
    dirs.push(PathBuf::from("/opt"));
    if let Ok(entries) = fs::read_dir("/opt") {
        dirs.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }

    let mut found = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            // Extension first, so we don't open every file in Downloads.
            if has_appimage_extension(&path) && is_appimage(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// The program an Exec= line runs, if it's an absolute path.
/// Handles quoting and a leading `env VAR=value …`.
pub fn exec_program(exec: &str) -> Option<PathBuf> {
    split_exec(exec)
        .into_iter()
        .skip_while(|word| word == "env" || is_env_assignment(word))
        .next()
        .filter(|word| word.starts_with('/'))
        .map(PathBuf::from)
}

/// The bare program name an Exec= line runs ("/opt/v2rayN/v2rayN %U" → "v2rayN").
pub fn exec_name(exec: &str) -> Option<String> {
    let word = split_exec(exec)
        .into_iter()
        .find(|word| word != "env" && !is_env_assignment(word))?;
    let name = Path::new(&word).file_name()?.to_string_lossy().into_owned();
    (!name.is_empty()).then_some(name)
}

fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Splits an Exec= value into words, following the desktop entry spec's quoting rules.
fn split_exec(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The AppImage a desktop entry launches, resolved to its real path.
pub fn launched_appimage(kf: &glib::KeyFile) -> Option<PathBuf> {
    let exec = kf.string("Desktop Entry", "Exec").ok()?;
    let program = fs::canonicalize(exec_program(&exec)?).ok()?;
    is_appimage(&program).then_some(program)
}

/// Launchers in the user's applications folder that start `target` (a real path).
pub fn user_launchers_for(target: &Path) -> Vec<PathBuf> {
    let dir = glib::user_data_dir().join("applications");
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "desktop") && p.is_file())
        .filter(|p| {
            let kf = glib::KeyFile::new();
            kf.load_from_file(p, glib::KeyFileFlags::NONE).is_ok()
                && launched_appimage(&kf).as_deref() == Some(target)
        })
        .collect()
}

/// "/home/me/Downloads/x" → "~/Downloads/x", for display.
pub fn tilde(path: &Path) -> String {
    match path.strip_prefix(glib::home_dir()) {
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_program_in_exec_lines() {
        let p = |s| exec_program(s).map(|p| p.display().to_string());
        assert_eq!(p("/home/me/Apps/Foo.AppImage %U").as_deref(), Some("/home/me/Apps/Foo.AppImage"));
        assert_eq!(
            p(r#""/home/me/My Apps/Foo.AppImage" --no-sandbox %F"#).as_deref(),
            Some("/home/me/My Apps/Foo.AppImage")
        );
        assert_eq!(
            p("env DESKTOPINTEGRATION=1 APPIMAGELAUNCHER_DISABLE=1 /opt/Foo.AppImage").as_deref(),
            Some("/opt/Foo.AppImage")
        );
        assert_eq!(p("firefox %u"), None);
        assert_eq!(exec_name("env A=1 /opt/v2rayN/v2rayN %U").as_deref(), Some("v2rayN"));
        assert_eq!(exec_name("claude-desktop %U").as_deref(), Some("claude-desktop"));
        assert_eq!(p(""), None);
    }
}
