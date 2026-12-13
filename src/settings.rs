//! Small preferences, kept in ~/.config/pluck/settings.ini.

use std::path::PathBuf;

use gtk::glib;

fn path() -> PathBuf {
    glib::user_config_dir().join("pluck").join("settings.ini")
}

fn load() -> glib::KeyFile {
    let file = glib::KeyFile::new();
    // A missing or broken file just means the defaults.
    let _ = file.load_from_file(path(), glib::KeyFileFlags::NONE);
    file
}

/// Whether the list is sorted by size (biggest first) rather than by name.
pub fn sort_by_size() -> bool {
    load().string("list", "sort").is_ok_and(|s| s == "size")
}

pub fn set_sort_by_size(by_size: bool) {
    let file = load();
    file.set_string("list", "sort", if by_size { "size" } else { "name" });
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = file.save_to_file(&path);
}
