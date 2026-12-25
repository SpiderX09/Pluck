//! Finds things in the Trash and moves them back.
//!
//! The Trash can hold several copies of one path, from different times. A copy is known by
//! its name in the Trash together with the time it was put there: after the Trash is
//! emptied, a name can be used again.

use std::fs;
use std::path::{Path, PathBuf};

use gtk::glib;

use crate::appimage;

/// How long before its history entry something may have been trashed. A batch can wait a
/// while for passwords in between.
const WINDOW: i64 = 60 * 60;

struct Item {
    info: PathBuf,
    name: String,
    /// Where it was before.
    path: String,
    /// Local time, as the Trash writes it: "2026-12-25T18:00:00".
    date: String,
}

impl Item {
    /// What the history remembers.
    fn id(&self) -> String {
        format!("{} {}", self.date, self.name)
    }

    fn time(&self) -> Option<i64> {
        glib::DateTime::from_iso8601(&self.date, Some(&glib::TimeZone::local()))
            .ok()
            .map(|t| t.to_unix())
    }
}

/// The Trash of the home folder. Other drives have their own, which isn't searched.
fn home_trash() -> PathBuf {
    glib::user_data_dir().join("Trash")
}

fn items(trash: &Path) -> Vec<Item> {
    let Ok(entries) = fs::read_dir(trash.join("info")) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let info = e.path();
            let name = info.file_name()?.to_str()?.strip_suffix(".trashinfo")?.to_string();
            let text = fs::read_to_string(&info).ok()?;
            let value = |key| text.lines().find_map(|l| l.strip_prefix(key));
            let path = glib::Uri::unescape_string(value("Path=")?, None::<&str>)?.to_string();
            let date = value("DeletionDate=").unwrap_or("").trim().to_string();
            // Its info can outlive the file.
            trash.join("files").join(&name).symlink_metadata().ok()?;
            Some(Item { info, name, path, date })
        })
        .collect()
}

/// For each path that was trashed just now, which copy in the Trash it is. Empty for ones
/// that aren't in the home Trash.
pub fn just_trashed(paths: &[String], now: i64) -> Vec<String> {
    just_trashed_in(&home_trash(), paths, now)
}

fn just_trashed_in(trash: &Path, paths: &[String], now: i64) -> Vec<String> {
    let items = items(trash);
    paths
        .iter()
        .map(|path| {
            recent(&items, path, now)
                .into_iter()
                .max_by_key(|item| item.time())
                .map(Item::id)
                .unwrap_or_default()
        })
        .collect()
}

/// Copies of a path that were trashed around `time`.
fn recent<'a>(items: &'a [Item], path: &str, time: i64) -> Vec<&'a Item> {
    items
        .iter()
        .filter(|item| item.path == path)
        .filter(|item| item.time().is_some_and(|t| (time - WINDOW..=time + 5).contains(&t)))
        .collect()
}

/// Moves files back to where they were. `ids` says which copies, as `just_trashed` gave
/// them; it's empty for entries from before 0.5.2. Only ever restores the copy that was
/// meant: when that's unclear, nothing is moved. Returns the paths restored, and what
/// went wrong.
pub fn restore(paths: &[String], ids: &[String], time: i64) -> (Vec<String>, Vec<String>) {
    restore_in(&home_trash(), paths, ids, time)
}

fn restore_in(
    trash: &Path,
    paths: &[String],
    ids: &[String],
    time: i64,
) -> (Vec<String>, Vec<String>) {
    let items = items(trash);
    let mut restored = Vec::new();
    let mut errors = Vec::new();
    for (i, original) in paths.iter().enumerate() {
        let target = Path::new(original);
        let mut fail = |why: &str| errors.push(format!("{}: {why}", appimage::tilde(target)));
        if target.symlink_metadata().is_ok() {
            fail("something is already there");
            continue;
        }
        let found: Vec<&Item> = match ids.get(i).filter(|id| !id.is_empty()) {
            Some(id) => items.iter().filter(|it| it.path == *original && it.id() == *id).collect(),
            None => recent(&items, original, time),
        };
        let item = match found[..] {
            [item] => item,
            [] if items.iter().any(|item| item.path == *original) => {
                fail(
                    "this copy isn't in the Trash any more. The Trash has a copy from another \
                     time; if you want that one, restore it there",
                );
                continue;
            }
            [] => {
                fail("not in the Trash of your home folder any more");
                continue;
            }
            _ => {
                fail(
                    "the Trash has several copies from around that time. Restore the one you \
                     want there",
                );
                continue;
            }
        };
        let moved = target
            .parent()
            .map(fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| fs::rename(trash.join("files").join(&item.name), target));
        match moved {
            Ok(()) => {
                let _ = fs::remove_file(&item.info);
                restored.push(original.clone());
            }
            Err(e) => fail(&e.to_string()),
        }
    }
    (restored, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        dir: PathBuf,
        trash: PathBuf,
        target: String,
    }

    impl Fake {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pluck-{name}-{}", std::process::id()));
            let trash = dir.join("Trash");
            fs::create_dir_all(trash.join("info")).unwrap();
            let target = dir.join("home/.config/my app").display().to_string();
            Fake { dir, trash, target }
        }

        fn put(&self, name: &str, date: &str) {
            fs::create_dir_all(self.trash.join("files").join(name)).unwrap();
            fs::write(self.trash.join("files").join(name).join("which"), date).unwrap();
            let path = self.target.replace(' ', "%20");
            let info = format!("[Trash Info]\nPath={path}\nDeletionDate={date}\n");
            fs::write(self.trash.join("info").join(format!("{name}.trashinfo")), info).unwrap();
        }

        fn empty(&self) {
            fs::remove_dir_all(self.trash.join("files")).unwrap();
            fs::remove_dir_all(self.trash.join("info")).unwrap();
            fs::create_dir_all(self.trash.join("info")).unwrap();
        }

        fn restore(&self, id: &str, time: i64) -> (Vec<String>, Vec<String>) {
            restore_in(&self.trash, std::slice::from_ref(&self.target), &[id.to_string()], time)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn at(day: i32, minute: i32) -> i64 {
        glib::DateTime::from_local(2026, 12, day, 10, minute, 0.0).unwrap().to_unix()
    }

    #[test]
    fn restores_exactly_the_copy_it_remembered() {
        let fake = Fake::new("exact");
        fake.put("my app", "2026-12-01T10:00:00");
        fake.put("my app.2", "2026-12-20T10:00:00");
        let paths = [fake.target.clone(), "/never/trashed".to_string()];
        let ids = just_trashed_in(&fake.trash, &paths, at(1, 0));
        assert_eq!(ids, ["2026-12-01T10:00:00 my app", ""]);

        let (restored, errors) = fake.restore(&ids[0], at(1, 0));
        assert_eq!((restored.len(), errors.len()), (1, 0));
        let which = fs::read_to_string(format!("{}/which", fake.target)).unwrap();
        assert_eq!(which, "2026-12-01T10:00:00");
        assert!(!fake.trash.join("info/my app.trashinfo").exists());

        // Never overwrites what is there now.
        let (restored, errors) = fake.restore("2026-12-20T10:00:00 my app.2", at(20, 0));
        assert!(restored.is_empty() && errors[0].contains("already there"));
    }

    #[test]
    fn never_restores_another_copy_instead() {
        let fake = Fake::new("other");
        fake.put("my app", "2026-12-01T10:00:00");
        let ids = just_trashed_in(&fake.trash, std::slice::from_ref(&fake.target), at(1, 0));
        // The Trash is emptied, and a later copy gets the same name.
        fake.empty();
        fake.put("my app", "2026-12-20T10:00:00");
        for id in [ids[0].as_str(), ""] {
            let (restored, errors) = fake.restore(id, at(1, 0));
            assert!(restored.is_empty(), "restored the wrong copy");
            assert!(errors[0].contains("from another time"), "{errors:?}");
        }
        fake.empty();
        assert!(fake.restore(&ids[0], at(1, 0)).1[0].contains("any more"));
    }

    #[test]
    fn older_entries_are_restored_only_when_clear() {
        let fake = Fake::new("older");
        fake.put("my app", "2026-12-01T10:00:00");
        fake.put("my app.2", "2026-12-01T10:20:00");
        let (restored, errors) = fake.restore("", at(1, 21));
        assert!(restored.is_empty() && errors[0].contains("several copies"), "{errors:?}");
        // Only the first was there at that time.
        assert_eq!(fake.restore("", at(1, 1)).0.len(), 1);
    }
}
