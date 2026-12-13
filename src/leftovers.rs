//! Finds files that removed apps leave behind, and cleans them up.
//!
//! Safety rules:
//! - Only look in a few known places in the home folder; never anywhere else.
//! - A folder must match one of the app's names exactly (ignoring case): no partial matches.
//! - Skip shared folders (fonts, icons, …) and anything still used by an installed app.
//! - Only items with strong evidence start checked. Name-only matches start unchecked.
//! - Files go to the Trash, never deleted. System settings are removed with `apt purge`,
//!   and only for packages that are already removed.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::appimage;
use crate::remove;
use crate::scan::{self, AppEntry, Source};

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A file or folder in the home folder, moved to the Trash.
    Path(PathBuf),
    /// System settings of an already-removed apt package, removed with `apt purge`.
    AptPurge(String),
    /// Packages apt installed as dependencies that nothing needs any more ("autoremove").
    AptAutoremove(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct Leftover {
    pub kind: Kind,
    /// Which app it belonged to, for display.
    pub app: String,
    pub size: u64,
    /// Why we think it belongs to the app.
    pub reason: String,
    /// Strong evidence: start with the box checked.
    pub suggested: bool,
}

impl Leftover {
    pub fn title(&self) -> String {
        match &self.kind {
            Kind::Path(path) => appimage::tilde(path),
            Kind::AptPurge(pkg) => format!("System settings of {pkg}"),
            Kind::AptAutoremove(pkgs) => format!(
                "{} unused package{}",
                pkgs.len(),
                if pkgs.len() == 1 { "" } else { "s" }
            ),
        }
    }

    pub fn needs_password(&self) -> bool {
        !matches!(self.kind, Kind::Path(_))
    }
}

/// Folder names apps share, or that hold the user's own things. Never offered.
const SHARED: &[&str] = &[
    "applications", "autostart", "backgrounds", "bin", "cache", "config", "containers",
    "dconf", "desktop", "desktop-directories", "documents", "downloads", "enchant",
    "environment.d", "evolution", "flatpak", "fontconfig", "fonts", "gnome-session",
    "gnome-settings-daemon", "gnome-shell", "goa-1.0", "gtk-2.0", "gtk-3.0", "gtk-4.0",
    "gvfs-metadata", "help", "ibus", "icc", "icons", "keyrings", "kio", "kservices5", "lib",
    "local", "menus", "mime", "mimeapps.list", "music", "nano", "pictures", "pipewire",
    "pki", "public", "pulse", "recently-used.xbel", "session", "share", "snap", "sounds",
    "speech-dispatcher", "state", "systemd", "templates", "themes", "tracker3", "trash",
    "user-dirs.dirs", "user-dirs.locale", "videos", "wireplumber", "xdg-desktop-portal",
    // Common dev and shell config in ~: never "app leftovers".
    "bashrc", "profile", "ssh", "gnupg", "gitconfig", "cargo", "rustup",
];

/// Wrappers in Exec= lines whose name says nothing about the app.
const WRAPPERS: &[&str] = &[
    "env", "sh", "bash", "flatpak", "snap", "python", "python3", "java", "mono", "wine",
    "electron", "gjs", "node", "pkexec", "sudo", "gtk-launch", "xdg-open", "gio",
];

/// Names an app's files may use. Identity names are its package/app ID (strong evidence);
/// hints are its display name, window class and program name (weaker).
struct Names {
    identity: Vec<String>,
    hints: Vec<String>,
}

fn names_for(app: &AppEntry) -> Names {
    let mut identity = Vec::new();
    let mut hints = vec![app.name.clone()];

    match app.source {
        Source::Apt | Source::Flatpak | Source::Snap => {
            if let Some(pkg) = &app.package {
                identity.push(pkg.clone());
                // org.gnome.Calculator → Calculator
                if let Some((_, last)) = pkg.rsplit_once('.') {
                    hints.push(last.to_string());
                }
            }
        }
        Source::AppImage => {
            // Obsidian-1.5.3-x86_64.AppImage → Obsidian
            if let Some(file) = &app.appimage
                && let Some(stem) = file.file_stem()
            {
                let stem = stem.to_string_lossy();
                hints.push(stem.split(['-', '_']).next().unwrap_or(&stem).to_string());
            }
        }
        Source::Other => {}
    }
    if let Some(file) = &app.desktop_file
        && let Some(stem) = file.file_stem()
    {
        // Snap launchers are named firefox_firefox.desktop: the snap name is enough.
        if app.source != Source::Snap {
            identity.push(stem.to_string_lossy().into_owned());
        }
    }
    hints.extend(app.wm_class.clone());
    if let Some(exec) = &app.exec_name
        && !WRAPPERS.contains(&exec.to_lowercase().as_str())
    {
        hints.push(exec.clone());
    }

    Names { identity, hints }
}

/// Every name used by an app that is still installed (lowercased). Their files stay.
fn installed_names() -> HashSet<String> {
    scan::scan_apps()
        .iter()
        .flat_map(|app| {
            let names = names_for(app);
            names.identity.into_iter().chain(names.hints)
        })
        .map(|n| n.to_lowercase())
        .collect()
}

/// Leftovers of an app that was just uninstalled. `removed` is what the uninstall removed
/// (apt package names), so their system settings can be offered too.
pub fn after_uninstall(app: &AppEntry, removed: &[String]) -> Vec<Leftover> {
    let installed = installed_names();
    let names = names_for(app);
    let mut found = search_home(&app.name, &names, &installed);

    if app.source == Source::Flatpak
        && let Some(id) = &app.package
    {
        found.extend(flatpak_data(&app.name, id));
    }
    if app.source == Source::Apt {
        let rc = removed_with_config();
        for pkg in removed.iter().filter(|p| rc.contains(*p)) {
            found.push(apt_purge(&app.name, pkg));
        }
        found.extend(autoremove_item(&app.name));
    }
    dedupe(found)
}

/// Leftovers of several apps uninstalled together, each with what its uninstall removed.
pub fn after_uninstall_many(apps: &[(AppEntry, Vec<String>)]) -> Vec<Leftover> {
    dedupe(apps.iter().flat_map(|(app, removed)| after_uninstall(app, removed)).collect())
}

/// Leftovers of apps removed some time ago.
pub fn orphans() -> Vec<Leftover> {
    let installed = installed_names();
    let mut found = Vec::new();

    // apt packages removed without purge: their name is all we know.
    for pkg in removed_with_config() {
        let names = Names { identity: vec![pkg.clone()], hints: Vec::new() };
        found.extend(search_home(&pkg, &names, &installed));
        found.push(apt_purge(&pkg, &pkg));
    }

    // Flatpak data with no matching installed app.
    let flatpaks = command_lines("flatpak", &["list", "--app", "--columns=application"]);
    if let Some(flatpaks) = flatpaks {
        for path in children(&glib::home_dir().join(".var/app")) {
            let id = file_name(&path);
            if !flatpaks.contains(&id) {
                found.push(path_leftover(&id, path, "Flatpak data of an app that isn't installed", true));
            }
        }
    }

    // Snap data with no matching installed snap. Skipped if snap can't be asked.
    let snaps = command_lines("snap", &["list"])
        .map(|lines| lines.iter().skip(1).filter_map(|l| l.split_whitespace().next().map(String::from)).collect::<HashSet<_>>());
    if let Some(snaps) = snaps {
        for path in children(&glib::home_dir().join("snap")) {
            let name = file_name(&path);
            if !snaps.contains(&name) {
                found.push(path_leftover(&name, path, "Snap data of a snap that isn't installed", true));
            }
        }
    }

    found.extend(autoremove_item("apt"));
    dedupe(found)
}

/// Exact name matches in the usual config/data/cache folders, plus ~/.<identity>.
fn search_home(app: &str, names: &Names, installed: &HashSet<String>) -> Vec<Leftover> {
    let usable = |n: &String| {
        let n = n.to_lowercase();
        n.len() >= 3 && !SHARED.contains(&n.as_str()) && !installed.contains(&n)
    };
    let identity: HashSet<String> =
        names.identity.iter().filter(|n| usable(n)).map(|n| n.to_lowercase()).collect();
    let hints: HashSet<String> =
        names.hints.iter().filter(|n| usable(n)).map(|n| n.to_lowercase()).collect();

    let home = glib::home_dir();
    let mut found = Vec::new();
    for dir in [".config", ".local/share", ".local/state", ".cache"] {
        for path in children(&home.join(dir)) {
            let name = file_name(&path).to_lowercase();
            if identity.contains(&name) {
                found.push(path_leftover(app, path, "Same name as the app's package or launcher", true));
            } else if hints.contains(&name) {
                found.push(path_leftover(
                    app,
                    path,
                    "Same name as the app. Check it's really this app's",
                    false,
                ));
            }
        }
    }
    // ~/.name only for identity names: names like "claude" are too easy to confuse.
    for path in children(&home) {
        let name = file_name(&path);
        if let Some(bare) = name.strip_prefix('.')
            && identity.contains(&bare.to_lowercase())
        {
            found.push(path_leftover(app, path, "Same name as the app's package or launcher", true));
        }
    }
    found
}

fn flatpak_data(app: &str, id: &str) -> Vec<Leftover> {
    let path = glib::home_dir().join(".var/app").join(id);
    if path.symlink_metadata().is_ok() {
        vec![path_leftover(app, path, "The app's Flatpak data folder", true)]
    } else {
        Vec::new()
    }
}

fn apt_purge(app: &str, pkg: &str) -> Leftover {
    Leftover {
        kind: Kind::AptPurge(pkg.to_string()),
        app: app.to_string(),
        size: 0,
        reason: "Config files in /etc, removed with “apt purge”. Needs your password".into(),
        suggested: true,
    }
}

/// The packages `apt autoremove` would remove, as one unchecked item. None if there are
/// none, or if the list includes anything protected or essential: that happens after a
/// desktop metapackage is removed, and running autoremove then can break the desktop.
fn autoremove_item(app: &str) -> Option<Leftover> {
    let pkgs = apt_simulate(&["autoremove"]).ok()?;
    if pkgs.is_empty() {
        return None;
    }
    let debs = scan::dpkg_status();
    if pkgs
        .iter()
        .any(|p| remove::is_protected(p) || debs.get(p).is_some_and(|i| i.essential))
    {
        return None;
    }
    let size = pkgs
        .iter()
        .filter_map(|p| debs.get(p))
        .map(|i| i.size_kib * 1024)
        .sum();
    let mut examples = pkgs.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
    if pkgs.len() > 4 {
        examples.push_str(", …");
    }
    Some(Leftover {
        kind: Kind::AptAutoremove(pkgs),
        app: app.to_string(),
        size,
        reason: format!(
            "Installed only to support other apps, and nothing needs them now ({examples}). \
             Removed like “apt autoremove”. Needs your password"
        ),
        suggested: false,
    })
}

/// Package names an apt-get dry run would remove or purge.
fn apt_simulate(args: &[&str]) -> Result<Vec<String>, String> {
    let out = Command::new("apt-get")
        .arg("-s")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("Remv ").or_else(|| l.strip_prefix("Purg ")))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(|name| name.split(':').next().unwrap_or(name).to_string())
        .collect())
}

fn path_leftover(app: &str, path: PathBuf, reason: &str, suggested: bool) -> Leftover {
    Leftover {
        size: disk_size(&path),
        kind: Kind::Path(path),
        app: app.to_string(),
        reason: reason.to_string(),
        suggested,
    }
}

/// apt packages that were removed but still have config files ("rc"), minus anything
/// boot-related: purging those can touch the bootloader or kernel files.
fn removed_with_config() -> Vec<String> {
    let Ok(text) = fs::read_to_string("/var/lib/dpkg/status") else { return Vec::new() };
    text.split("\n\n")
        .filter(|para| para.lines().any(|l| l == "Status: deinstall ok config-files"))
        .filter_map(|para| para.lines().find_map(|l| l.strip_prefix("Package: ")))
        .map(|p| p.trim().to_string())
        .filter(|p| !remove::is_protected(p) && !p.starts_with("linux-"))
        .collect()
}

fn dedupe(items: Vec<Leftover>) -> Vec<Leftover> {
    let mut seen = Vec::new();
    let mut out: Vec<Leftover> = Vec::new();
    for item in items {
        if !seen.contains(&item.kind) {
            seen.push(item.kind.clone());
            out.push(item);
        }
    }
    out
}

/// Moves the chosen files to the Trash and purges the chosen packages.
/// Returns one message per item that failed.
pub fn clean(items: &[Leftover]) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let mut purge = Vec::new();

    for item in items {
        match &item.kind {
            Kind::Path(path) => {
                if !is_cleanable(path) {
                    errors.push(format!("{}: not in a folder this app cleans", appimage::tilde(path)));
                } else if let Err(e) = gio::File::for_path(path).trash(None::<&gio::Cancellable>) {
                    errors.push(format!("{}: {}", appimage::tilde(path), e.message()));
                }
            }
            Kind::AptPurge(pkg) => {
                // Only packages that are still "removed, config left" right now.
                if removed_with_config().contains(pkg) {
                    purge.push(pkg.clone());
                } else {
                    errors.push(format!("{pkg}: no longer a removed package, skipped"));
                }
            }
            Kind::AptAutoremove(pkgs) => {
                // Only if apt would still remove exactly these.
                let now = apt_simulate(&["autoremove"]).unwrap_or_default();
                if sorted(&now) == sorted(pkgs) {
                    purge.extend(pkgs.iter().cloned());
                } else {
                    errors.push(
                        "Unused packages: the list changed since you looked, so they were kept"
                            .into(),
                    );
                }
            }
        }
    }

    // One apt call for both, so one password prompt. A dry run first must remove exactly
    // the chosen packages and nothing else.
    if !purge.is_empty() {
        let mut args = vec!["purge"];
        args.extend(purge.iter().map(String::as_str));
        match apt_simulate(&args) {
            Ok(plan) if sorted(&plan) == sorted(&purge) => {}
            _ => {
                errors.push(
                    "apt would remove more than you chose, so no packages were removed".into(),
                );
                purge.clear();
            }
        }
    }

    if !purge.is_empty() {
        let mut cmd = Command::new("pkexec");
        cmd.args(["/usr/bin/env", "DEBIAN_FRONTEND=noninteractive", "/usr/bin/apt-get", "purge", "-y"])
            .args(&purge)
            .env("LC_ALL", "C");
        match cmd.output() {
            Ok(out) if out.status.success() => {}
            Ok(out) if out.status.code() == Some(126) => {
                errors.push("System settings: password prompt closed, so they were kept".into());
            }
            Ok(out) => errors.push(format!(
                "apt purge failed: {}",
                String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("unknown error")
            )),
            Err(e) => errors.push(format!("Couldn't run apt purge: {e}")),
        }
    }

    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

fn sorted(list: &[String]) -> Vec<String> {
    let mut list = list.to_vec();
    list.sort();
    list.dedup();
    list
}

/// A last check before trashing: directly inside one of the folders we search,
/// and not one of those folders itself.
fn is_cleanable(path: &Path) -> bool {
    let home = glib::home_dir();
    let parents = [
        home.clone(),
        home.join(".config"),
        home.join(".local/share"),
        home.join(".local/state"),
        home.join(".cache"),
        home.join(".var/app"),
        home.join("snap"),
    ];
    let Some(parent) = path.parent() else { return false };
    let name = file_name(path).to_lowercase();
    parents.iter().any(|p| p == parent)
        && !parents.iter().any(|p| p == path)
        && !SHARED.contains(&name.trim_start_matches('.'))
        && path.symlink_metadata().is_ok()
}

fn children(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Size on disk, not following symlinks.
fn disk_size(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else { return 0 };
    if meta.is_dir() {
        children(path).iter().map(|p| disk_size(p)).sum()
    } else {
        meta.len()
    }
}

/// Output lines of a command, or None if it couldn't run or failed.
fn command_lines(program: &str, args: &[&str]) -> Option<HashSet<String>> {
    let out = Command::new(program).args(args).env("LC_ALL", "C").output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(source: Source, package: &str, name: &str) -> AppEntry {
        AppEntry {
            name: name.into(),
            icon: None,
            desktop_file: Some(format!("/usr/share/applications/{package}.desktop").into()),
            source,
            package: Some(package.into()),
            appimage: None,
            size: None,
            size_bytes: 0,
            essential: false,
            user_install: false,
            wm_class: None,
            exec_name: Some("flatpak".into()),
        }
    }

    #[test]
    fn package_is_identity_and_display_name_is_only_a_hint() {
        let names = names_for(&app(Source::Apt, "claude-desktop", "Claude"));
        assert!(names.identity.contains(&"claude-desktop".to_string()));
        assert!(names.hints.contains(&"Claude".to_string()));
        assert!(!names.identity.contains(&"Claude".to_string()));
    }

    #[test]
    fn wrapper_programs_are_not_names() {
        let names = names_for(&app(Source::Flatpak, "org.gnome.Weather", "Weather"));
        assert!(!names.hints.iter().any(|n| n == "flatpak"));
        assert!(names.hints.contains(&"Weather".to_string()));
    }

    #[test]
    fn never_cleans_the_search_folders_themselves() {
        let home = glib::home_dir();
        assert!(!is_cleanable(&home.join(".config")));
        assert!(!is_cleanable(&home.join(".local/share/fonts")));
        assert!(!is_cleanable(&home.join("Documents/anything")));
        assert!(!is_cleanable(Path::new("/etc/passwd")));
    }
}
