//! Finds the apps installed on this system and works out where each one came from.
//!
//! Runs on a background thread: everything here returns plain data (no GTK objects).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gtk::glib;

use crate::appimage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Apt,
    Flatpak,
    Snap,
    AppImage,
    Other,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Apt => "apt",
            Source::Flatpak => "Flatpak",
            Source::Snap => "Snap",
            Source::AppImage => "AppImage",
            Source::Other => "Unknown source",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        [Source::Apt, Source::Flatpak, Source::Snap, Source::AppImage, Source::Other]
            .into_iter()
            .find(|s| s.label() == label)
    }
}

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub name: String,
    /// Icon theme name, or an absolute path to an image file.
    pub icon: Option<String>,
    /// The launcher. None for an AppImage file that has no launcher.
    pub desktop_file: Option<PathBuf>,
    pub source: Source,
    /// apt package name, Flatpak app ID or Snap name; for AppImages, the file path to show.
    pub package: Option<String>,
    /// For AppImages: the real path of the AppImage file.
    pub appimage: Option<PathBuf>,
    pub size: Option<String>,
    /// The same size in bytes, for sorting. 0 when unknown.
    pub size_bytes: u64,
    /// apt marks it Essential or Priority: required. Never offer to remove these.
    pub essential: bool,
    /// Installed for this user only (~/.local), not system-wide. Matters for Flatpak.
    pub user_install: bool,
    /// StartupWMClass and the program name from Exec=: more names its files may use.
    pub wm_class: Option<String>,
    pub exec_name: Option<String>,
}

const GROUP: &str = "Desktop Entry";

impl AppEntry {
    fn set_size(&mut self, bytes: u64) {
        self.size_bytes = bytes;
        self.size = format_bytes(bytes);
    }
}

pub fn scan_apps() -> Vec<AppEntry> {
    let mut apps: Vec<AppEntry> = find_desktop_files()
        .iter()
        .filter_map(|path| read_desktop_file(path))
        .collect();

    // apt: ask dpkg once which package owns each remaining .desktop file.
    // A copy in ~/.local/share/applications hides the system one, so check that too.
    let candidates: HashMap<PathBuf, Vec<PathBuf>> = apps
        .iter()
        .filter(|a| a.source == Source::Other)
        .filter_map(|a| a.desktop_file.clone())
        .map(|file| {
            let list = owner_candidates(&file);
            (file, list)
        })
        .collect();
    let all: Vec<PathBuf> = candidates.values().flatten().cloned().collect();
    let owners = dpkg_owners(&all);
    let debs = dpkg_status();
    let flatpaks = flatpak_sizes();

    for app in &mut apps {
        match app.source {
            Source::Other => {
                let owner = app
                    .desktop_file
                    .as_ref()
                    .and_then(|f| candidates.get(f))
                    .into_iter()
                    .flatten()
                    .find_map(|p| owners.get(p));
                if let Some(pkg) = owner {
                    // A package that ships an AppImage is still managed by apt.
                    app.appimage = None;
                    app.source = Source::Apt;
                    app.package = Some(pkg.clone());
                    if let Some(info) = debs.get(pkg) {
                        app.set_size(info.size_kib * 1024);
                        app.essential = info.essential;
                    }
                } else if let Some(file) = app.appimage.clone() {
                    app.source = Source::AppImage;
                    app.package = Some(appimage::tilde(&file));
                    app.set_size(fs::metadata(&file).map(|m| m.len()).unwrap_or(0));
                    app.user_install = file.starts_with(glib::home_dir());
                }
            }
            Source::Flatpak => {
                let bytes = app.package.as_ref().and_then(|id| flatpaks.get(id)).copied();
                app.set_size(bytes.unwrap_or(0));
            }
            Source::Snap => {
                let bytes = app.package.as_deref().map(snap_size).unwrap_or(0);
                app.set_size(bytes);
            }
            Source::Apt | Source::AppImage => {}
        }
    }

    // AppImage files with no launcher.
    let launched: HashSet<PathBuf> = apps.iter().filter_map(|a| a.appimage.clone()).collect();
    for file in appimage::find_loose() {
        let Ok(real) = fs::canonicalize(&file) else { continue };
        if launched.contains(&real) {
            continue;
        }
        let bytes = fs::metadata(&real).map(|m| m.len()).unwrap_or(0);
        apps.push(AppEntry {
            name: file.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            icon: None,
            desktop_file: None,
            source: Source::AppImage,
            package: Some(appimage::tilde(&real)),
            appimage: Some(real.clone()),
            size: format_bytes(bytes),
            size_bytes: bytes,
            essential: false,
            user_install: real.starts_with(glib::home_dir()),
            wm_class: None,
            exec_name: None,
        });
    }

    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    apps
}

/// Every .desktop file in the XDG application dirs, user dir first.
/// When the same desktop ID appears twice, the first one found wins (XDG rule).
fn find_desktop_files() -> Vec<PathBuf> {
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());

    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for dir in dirs {
        let base = dir.join("applications");
        collect_desktop_files(&base, &base, &mut seen, &mut files);
    }
    files
}

fn collect_desktop_files(
    base: &Path,
    dir: &Path,
    seen: &mut HashSet<String>,
    files: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_desktop_files(base, &path, seen, files);
        } else if path.extension().is_some_and(|ext| ext == "desktop") {
            let id = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('/', "-");
            if seen.insert(id) {
                files.push(path);
            }
        }
    }
}

fn read_desktop_file(path: &Path) -> Option<AppEntry> {
    let kf = glib::KeyFile::new();
    kf.load_from_file(path, glib::KeyFileFlags::NONE).ok()?;

    if kf.string(GROUP, "Type").ok()? != "Application" {
        return None;
    }
    let flag = |key| kf.boolean(GROUP, key).unwrap_or(false);
    if flag("NoDisplay") || flag("Hidden") {
        return None;
    }

    let name = kf.locale_string(GROUP, "Name", None).ok()?.to_string();
    let icon = kf
        .string(GROUP, "Icon")
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());

    let (source, package) = if let Ok(id) = kf.string(GROUP, "X-Flatpak") {
        (Source::Flatpak, Some(id.to_string()))
    } else if path.starts_with("/var/lib/snapd/") {
        let snap = kf
            .string(GROUP, "X-SnapInstanceName")
            .ok()
            .map(|s| s.to_string())
            .or_else(|| {
                let stem = path.file_stem()?.to_string_lossy();
                Some(stem.split('_').next()?.to_string())
            });
        (Source::Snap, snap)
    } else {
        (Source::Other, None)
    };

    Some(AppEntry {
        name,
        icon,
        desktop_file: Some(path.to_path_buf()),
        // Only kept if dpkg turns out not to own the launcher.
        appimage: if source == Source::Other { appimage::launched_appimage(&kf) } else { None },
        source,
        package,
        size: None,
        size_bytes: 0,
        essential: false,
        user_install: path.starts_with(glib::user_data_dir()),
        wm_class: kf.string(GROUP, "StartupWMClass").ok().map(|s| s.to_string()),
        exec_name: kf
            .string(GROUP, "Exec")
            .ok()
            .and_then(|e| appimage::exec_name(&e)),
    })
}

/// The file itself, plus the system copies it hides if it lives in the user's dir.
fn owner_candidates(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if let Ok(rel) = path.strip_prefix(glib::user_data_dir().join("applications")) {
        out.extend(
            glib::system_data_dirs()
                .into_iter()
                .map(|dir| dir.join("applications").join(rel))
                .filter(|p| p.exists()),
        );
    }
    out
}

fn format_bytes(bytes: u64) -> Option<String> {
    (bytes > 0).then(|| glib::format_size(bytes).to_string())
}

/// Disk used by every revision of a snap kept in /var/lib/snapd/snaps.
fn snap_size(name: &str) -> u64 {
    let Ok(entries) = fs::read_dir("/var/lib/snapd/snaps") else { return 0 };
    entries
        .flatten()
        .filter(|e| {
            let file = e.file_name();
            let file = file.to_string_lossy();
            file.strip_suffix(".snap")
                .and_then(|s| s.rsplit_once('_'))
                .is_some_and(|(snap, _rev)| snap == name)
        })
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Maps each path to the apt package that installed it, using one dpkg-query call.
fn dpkg_owners(paths: &[PathBuf]) -> HashMap<PathBuf, String> {
    let mut map = HashMap::new();
    if paths.is_empty() {
        return map;
    }
    // Paths dpkg doesn't know go to stderr and make the exit code 1; that's expected.
    let Ok(out) = Command::new("dpkg-query").arg("-S").args(paths).output() else {
        return map;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.starts_with("diversion ") {
            continue;
        }
        let Some((pkgs, path)) = line.split_once(": ") else { continue };
        // "pkg-a, pkg-b: path" when shared; "pkg:amd64" on multi-arch.
        let pkg = pkgs.split(", ").next().unwrap_or(pkgs);
        let pkg = pkg.split(':').next().unwrap_or(pkg);
        map.insert(PathBuf::from(path), pkg.to_string());
    }
    map
}

pub struct DebInfo {
    pub size_kib: u64,
    pub essential: bool,
}

/// Installed size and essential flag of every installed apt package.
pub fn dpkg_status() -> HashMap<String, DebInfo> {
    let mut map = HashMap::new();
    let Ok(text) = fs::read_to_string("/var/lib/dpkg/status") else {
        return map;
    };
    for para in text.split("\n\n") {
        let (mut name, mut size_kib, mut essential, mut installed) = (None, 0, false, false);
        for line in para.lines() {
            if let Some(v) = line.strip_prefix("Package: ") {
                name = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("Installed-Size: ") {
                size_kib = v.trim().parse().unwrap_or(0);
            } else if line == "Essential: yes" || line == "Priority: required" {
                essential = true;
            } else if let Some(v) = line.strip_prefix("Status: ") {
                installed = v.trim().ends_with(" installed");
            }
        }
        if let Some(name) = name
            && installed
        {
            map.insert(name.to_string(), DebInfo { size_kib, essential });
        }
    }
    map
}

/// Flatpak app ID → installed size in bytes.
fn flatpak_sizes() -> HashMap<String, u64> {
    let Ok(out) = Command::new("flatpak")
        .args(["list", "--app", "--columns=application,size"])
        .output()
    else {
        return HashMap::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let id = cols.next()?.trim();
            let size = cols.next()?.trim();
            Some((id.to_string(), parse_size(size)?))
        })
        .collect()
}

/// Parses a size the way GLib prints it ("1.2 GB", "705.3 kB", "12 bytes") into bytes.
pub fn parse_size(text: &str) -> Option<u64> {
    // Flatpak may print a no-break space between number and unit.
    let text = text.replace('\u{a0}', " ");
    let (number, unit) = text.trim().split_once(' ')?;
    let number: f64 = number.replace(',', ".").parse().ok()?;
    let factor = match unit.trim() {
        "bytes" | "byte" | "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * factor) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flatpak_sizes() {
        assert_eq!(parse_size("1.2 GB"), Some(1_200_000_000));
        assert_eq!(parse_size("705.3\u{a0}kB"), Some(705_300));
        assert_eq!(parse_size("12 bytes"), Some(12));
        assert_eq!(parse_size("huge"), None);
    }
}
