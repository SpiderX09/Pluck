//! Remembers what was uninstalled, so it can be reinstalled later.
//!
//! Stored as one line per uninstall in ~/.local/share/uninstaller/history.tsv:
//! time, source, app name, packages (separated by \x1f), Flatpak scope, Flatpak remote.

use std::fs;
use std::io::Write;
use std::path::PathBuf;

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
}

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
        }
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
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            self.time,
            self.source.label(),
            clean(&self.name),
            self.packages.iter().map(|p| clean(p)).collect::<Vec<_>>().join("\x1f"),
            if self.user_install { "user" } else { "system" },
            self.origin.as_deref().map(clean).unwrap_or_default(),
        )
    }

    fn from_line(line: &str) -> Option<Self> {
        let mut cols = line.split('\t');
        let time = cols.next()?.parse().ok()?;
        let source = Source::from_label(cols.next()?)?;
        let name = cols.next()?.to_string();
        let packages: Vec<String> = cols
            .next()?
            .split('\x1f')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect();
        let user_install = cols.next() == Some("user");
        let origin = cols.next().filter(|o| !o.is_empty()).map(String::from);
        (!packages.is_empty()).then_some(Entry { time, source, name, packages, user_install, origin })
    }
}

fn path() -> PathBuf {
    // Placeholder folder name until the app has a real name.
    glib::user_data_dir().join("uninstaller").join("history.tsv")
}

pub fn add(entry: &Entry) -> std::io::Result<()> {
    let path = path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", entry.to_line())
}

/// Newest first. Lines that can't be read are skipped.
pub fn load() -> Vec<Entry> {
    let text = fs::read_to_string(path()).unwrap_or_default();
    let mut entries: Vec<Entry> = text.lines().filter_map(Entry::from_line).collect();
    entries.reverse();
    entries
}

pub fn remove(entry: &Entry) -> std::io::Result<()> {
    let keep: Vec<String> = load()
        .into_iter()
        .rev()
        .filter(|e| !(e.time == entry.time && e.name == entry.name))
        .map(|e| e.to_line() + "\n")
        .collect();
    fs::write(path(), keep.concat())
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
        };
        let back = Entry::from_line(&entry.to_line()).unwrap();
        assert_eq!(back.name, "Odd Name");
        assert_eq!(back.packages, entry.packages);
        assert_eq!(back.source, Source::AppImage);

        let flatpak = Entry { source: Source::Flatpak, origin: Some("flathub".into()), ..entry };
        assert_eq!(Entry::from_line(&flatpak.to_line()).unwrap().origin.as_deref(), Some("flathub"));
    }
}
