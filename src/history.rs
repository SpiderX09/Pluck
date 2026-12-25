//! Remembers what was uninstalled and cleaned up, so it can be brought back later.
//!
//! Stored as one line per entry in ~/.local/share/pluck/history.tsv:
//! time, source ("Cleanup" for cleanups), name, packages (separated by \x1f), Flatpak
//! scope, Flatpak remote, things removed for good (separated by \x1f).
//!
//! The file is only added to, or replaced in one step, so a crash can't leave half of it.
//! Lines this version can't read are left as they are.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use gtk::glib;

use crate::scan::Source;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Unix time of the uninstall. Together with `name`, identifies the entry.
    pub time: i64,
    pub source: Source,
    pub name: String,
    /// apt: every package removed. Snap: the snap name. Flatpak: the app ID.
    /// AppImage: the original paths of the files moved to the Trash.
    pub packages: Vec<String>,
    /// Flatpak only: installed for the user rather than system-wide.
    pub user_install: bool,
    /// Flatpak only: the remote it came from, e.g. "flathub".
    pub origin: Option<String>,
    /// A cleanup of leftovers. `packages` then holds the original paths of what went to
    /// the Trash, and `source` means nothing.
    pub cleanup: bool,
    /// Cleanups only: what was removed for good, for display.
    pub gone: Vec<String>,
}

const CLEANUP: &str = "Cleanup";

impl Entry {
    pub fn new(
        source: Source,
        name: &str,
        packages: Vec<String>,
        user_install: bool,
        origin: Option<String>,
    ) -> Self {
        Entry {
            time: glib::DateTime::now_utc().map(|t| t.to_unix()).unwrap_or(0),
            source,
            name: name.to_string(),
            packages,
            user_install,
            origin,
            cleanup: false,
            gone: Vec::new(),
        }
    }

    pub fn cleanup(name: &str, trashed: Vec<String>, gone: Vec<String>) -> Self {
        Entry {
            cleanup: true,
            gone,
            ..Entry::new(Source::Other, name, trashed, false, None)
        }
    }

    /// "apt", "Snap", …, or "Cleanup".
    pub fn label(&self) -> &'static str {
        if self.cleanup { CLEANUP } else { self.source.label() }
    }

    /// Whether getting it back means moving files out of the Trash.
    pub fn is_in_trash(&self) -> bool {
        self.cleanup || self.source == Source::AppImage
    }

    /// e.g. "13 Dec 2026, 21:30"
    pub fn when(&self) -> String {
        glib::DateTime::from_unix_local(self.time)
            .and_then(|t| t.format("%-d %b %Y, %H:%M"))
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    fn to_line(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r', '\x1f'], " ");
        let list = |l: &[String]| l.iter().map(|p| clean(p)).collect::<Vec<_>>().join("\x1f");
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.time,
            self.label(),
            clean(&self.name),
            list(&self.packages),
            if self.user_install { "user" } else { "system" },
            self.origin.as_deref().map(clean).unwrap_or_default(),
            list(&self.gone),
        )
    }

    fn from_line(line: &str) -> Option<Self> {
        let mut cols = line.split('\t');
        let time = cols.next()?.parse().ok()?;
        let label = cols.next()?;
        let cleanup = label == CLEANUP;
        let source = if cleanup { Source::Other } else { Source::from_label(label)? };
        let name = cols.next()?.to_string();
        let list = |text: &str| -> Vec<String> {
            text.split('\x1f').filter(|p| !p.is_empty()).map(String::from).collect()
        };
        let packages = list(cols.next()?);
        let user_install = cols.next() == Some("user");
        let origin = cols.next().filter(|o| !o.is_empty()).map(String::from);
        // Missing in files from before 0.4.
        let gone = list(cols.next().unwrap_or(""));
        (!packages.is_empty() || (cleanup && !gone.is_empty())).then_some(Entry {
            time,
            source,
            name,
            packages,
            user_install,
            origin,
            cleanup,
            gone,
        })
    }
}

fn path() -> PathBuf {
    glib::user_data_dir().join("pluck").join("history.tsv")
}

pub fn add(entry: &Entry) -> io::Result<()> {
    add_to(&path(), entry)
}

fn add_to(path: &Path, entry: &Entry) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // If a crash cut the last line short, don't glue this one onto it.
    let cut_short = fs::read(path).is_ok_and(|text| text.last().is_some_and(|b| *b != b'\n'));
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    let start = if cut_short { "\n" } else { "" };
    file.write_all(format!("{start}{}\n", entry.to_line()).as_bytes())
}

/// Newest first. Lines that can't be read are skipped.
pub fn load() -> Vec<Entry> {
    load_from(&path())
}

fn load_from(path: &Path) -> Vec<Entry> {
    // Not read_to_string: one damaged byte would hide the whole history.
    let bytes = fs::read(path).unwrap_or_default();
    let mut entries: Vec<Entry> =
        String::from_utf8_lossy(&bytes).lines().filter_map(Entry::from_line).collect();
    entries.reverse();
    entries
}

pub fn remove(entry: &Entry) -> io::Result<()> {
    replace_in(&path(), entry, None)
}

pub fn clear() -> io::Result<()> {
    fs::remove_file(path())
}

/// Swaps an entry for a changed one, such as after only part of it was restored.
pub fn replace(entry: &Entry, with: &Entry) -> io::Result<()> {
    replace_in(&path(), entry, Some(with))
}

fn replace_in(path: &Path, entry: &Entry, with: Option<&Entry>) -> io::Result<()> {
    let old = fs::read(path)?;
    let mut new = Vec::with_capacity(old.len());
    for line in old.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let found = Entry::from_line(&String::from_utf8_lossy(line))
            .is_some_and(|e| e.time == entry.time && e.name == entry.name);
        match with {
            _ if !found => new.extend_from_slice(line),
            Some(with) => new.extend_from_slice(with.to_line().as_bytes()),
            None => continue,
        }
        new.push(b'\n');
    }
    // Writes a new file, then renames it over the old one.
    glib::file_set_contents(path, &new).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_round_trip() {
        let entry = Entry {
            time: 1_797_000_000,
            source: Source::AppImage,
            name: "Odd\tName".into(),
            packages: vec!["/home/me/A, B.AppImage".into(), "/home/me/.local/share/applications/a.desktop".into()],
            user_install: true,
            origin: None,
            cleanup: false,
            gone: Vec::new(),
        };
        let back = Entry::from_line(&entry.to_line()).unwrap();
        assert_eq!(back.name, "Odd Name");
        assert_eq!(back.packages, entry.packages);
        assert_eq!(back.source, Source::AppImage);

        let flatpak = Entry { source: Source::Flatpak, origin: Some("flathub".into()), ..entry };
        assert_eq!(Entry::from_line(&flatpak.to_line()).unwrap().origin.as_deref(), Some("flathub"));
    }

    #[test]
    fn cleanups_and_older_files_are_read() {
        let entry = Entry::cleanup("Foo", vec![], vec!["runtime a".into(), "runtime b".into()]);
        let back = Entry::from_line(&entry.to_line()).unwrap();
        assert!(back.cleanup && back.packages.is_empty());
        assert_eq!(back.gone, entry.gone);
        // As 0.3 wrote it: no last column.
        let old = Entry::from_line("1797000000\tapt\tCalc\tgnome-calculator\tsystem\t").unwrap();
        assert!(!old.cleanup && old.gone.is_empty());
        assert_eq!(old.packages, ["gnome-calculator"]);
    }

    #[test]
    fn damaged_history_keeps_everything_else() {
        let dir = std::env::temp_dir().join(format!("pluck-history-{}", std::process::id()));
        let file = dir.join("history.tsv");
        let entry = |time, name: &str| Entry {
            time,
            ..Entry::new(Source::Apt, name, vec!["pkg".into()], false, None)
        };
        add_to(&file, &entry(1, "One")).unwrap();
        // A line from a newer version, a damaged byte, and a last line cut short.
        let mut bytes = fs::read(&file).unwrap();
        bytes.extend_from_slice(b"2\tFuture\tkind\tof\tline\nbroken \xff\n3\tap");
        fs::write(&file, &bytes).unwrap();
        add_to(&file, &entry(4, "Four")).unwrap();

        let names = |f: &Path| load_from(f).iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&file), ["Four", "One"]);
        replace_in(&file, &entry(1, "One"), None).unwrap();
        assert_eq!(names(&file), ["Four"]);
        let left = fs::read(&file).unwrap();
        for kept in [&b"2\tFuture\tkind"[..], b"broken \xff\n", b"3\tap\n"] {
            assert!(left.windows(kept.len()).any(|w| w == kept), "{kept:?}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
