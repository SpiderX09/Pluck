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
use std::io::Write;
use std::process::{Command, Stdio};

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
    /// Old versions Snap keeps after updates ("disabled" revisions): (snap, revision).
    SnapRevisions(Vec<(String, String)>),
    /// Runtimes no installed Flatpak app needs, as "id/branch", in the user's own
    /// installation (`user`) or the system one.
    FlatpakUnused { user: bool, refs: Vec<String> },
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
            Kind::AptAutoremove(pkgs) => count(pkgs.len(), "unused package"),
            Kind::SnapRevisions(revs) => count(revs.len(), "old snap version"),
            Kind::FlatpakUnused { user, refs } => {
                let title = count(refs.len(), "unused Flatpak runtime");
                if *user { title } else { format!("{title} (for all users)") }
            }
        }
    }

    pub fn needs_password(&self) -> bool {
        !matches!(self.kind, Kind::Path(_) | Kind::FlatpakUnused { user: true, .. })
    }

    /// Removed for good rather than moved to the Trash.
    pub fn is_permanent(&self) -> bool {
        !matches!(self.kind, Kind::Path(_))
    }
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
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
                identity.push(scan::bare_name(pkg).to_string());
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

/// Every name used by an app or apt package that is still installed (lowercased).
/// Their files stay. Packages count too: command-line programs have no launcher.
fn installed_names() -> HashSet<String> {
    let packages = scan::dpkg_status()
        .into_iter()
        .filter(|(_, info)| !info.only_config)
        .map(|(pkg, _)| scan::bare_name(&pkg).to_string());
    scan::scan_apps()
        .iter()
        .flat_map(|app| {
            let names = names_for(app);
            names.identity.into_iter().chain(names.hints)
        })
        .chain(packages)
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
        // The same app can be installed twice, for the user and system-wide, and both
        // use one data folder. Kept too if Flatpak can't be asked.
        if installed_flatpaks().is_some_and(|ids| !ids.contains(id)) {
            found.extend(flatpak_data(&app.name, id));
        }
        found.extend(flatpak_unused_item(&app.name, app.user_install));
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
        let names = Names { identity: vec![scan::bare_name(&pkg).to_string()], hints: Vec::new() };
        found.extend(search_home(&pkg, &names, &installed));
        found.push(apt_purge(&pkg, &pkg));
    }

    // Flatpak data with no matching installed app.
    if let Some(flatpaks) = installed_flatpaks() {
        for path in children(&glib::home_dir().join(".var/app")) {
            let id = file_name(&path);
            if !flatpaks.contains(&id) {
                found.push(path_leftover(&id, path, "Flatpak data of an app that isn't installed", true));
            }
        }
    }

    // Snap data with no matching installed snap. Skipped if snap can't be asked.
    if let Some(snaps) = installed_snaps() {
        for path in children(&glib::home_dir().join("snap")) {
            let name = file_name(&path);
            if !snaps.contains(&name) {
                found.push(path_leftover(&name, path, "Snap data of a snap that isn't installed", true));
            }
        }
    }

    found.extend(autoremove_item("apt"));
    found.extend(snap_revisions_item("snap"));
    found.extend(flatpak_unused_item("flatpak", true));
    found.extend(flatpak_unused_item("flatpak", false));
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
        reason: "Config files in /etc, removed for good with “apt purge”. Needs your password".into(),
        suggested: false,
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

/// IDs of installed Flatpak apps, for the user and system-wide. None if it can't be asked.
fn installed_flatpaks() -> Option<HashSet<String>> {
    command_lines("flatpak", &["list", "--app", "--columns=application"])
}

/// Names of installed snaps, or None if snap can't be asked.
pub fn installed_snaps() -> Option<HashSet<String>> {
    let out = Command::new("snap").arg("list").env("LC_ALL", "C").output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_snap_names(&String::from_utf8_lossy(&out.stdout))
}

/// The first column of `snap list`, without its header row. Kept in order until the
/// header is gone: an earlier version skipped "the first line" of an unordered set,
/// which dropped a random installed snap and offered its data as a leftover.
fn parse_snap_names(text: &str) -> Option<HashSet<String>> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    match lines.next() {
        Some(header) if header.split_whitespace().next() == Some("Name") => {}
        // Not the format we know: skip the check, so no snap data looks orphaned.
        _ => return None,
    }
    Some(lines.filter_map(|l| l.split_whitespace().next().map(String::from)).collect())
}

/// Old versions of snaps, which Snap keeps so it can go back after an update.
fn old_snap_revisions() -> Vec<(String, String)> {
    let Some(out) = Command::new("snap")
        .args(["list", "--all"])
        .env("LC_ALL", "C")
        .output()
        .ok()
        .filter(|o| o.status.success())
    else {
        return Vec::new();
    };
    parse_snap_list(&String::from_utf8_lossy(&out.stdout))
}

/// (name, revision) of every "disabled" row of `snap list --all`.
fn parse_snap_list(text: &str) -> Vec<(String, String)> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (name, rev, notes) = (fields.first()?, fields.get(2)?, fields.last()?);
            let disabled = fields.len() >= 6 && notes.split(',').any(|n| n == "disabled");
            let name_ok = !name.is_empty()
                && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            let rev_ok = !rev.is_empty() && rev.chars().all(|c| c.is_ascii_digit());
            (disabled && name_ok && rev_ok).then(|| (name.to_string(), rev.to_string()))
        })
        .collect()
}

fn snap_revisions_item(app: &str) -> Option<Leftover> {
    let revs = old_snap_revisions();
    if revs.is_empty() {
        return None;
    }
    let size = revs
        .iter()
        .filter_map(|(name, rev)| fs::metadata(format!("/var/lib/snapd/snaps/{name}_{rev}.snap")).ok())
        .map(|m| m.len())
        .sum();
    let mut names: Vec<&str> = revs.iter().map(|(n, _)| n.as_str()).collect();
    names.dedup();
    Some(Leftover {
        kind: Kind::SnapRevisions(revs.clone()),
        app: app.to_string(),
        size,
        reason: format!(
            "Copies Snap keeps of the versions before the last update ({}). The versions \
             you use stay; you just can't go back with “snap revert”. Needs your password",
            examples(&names)
        ),
        suggested: false,
    })
}

/// Runtimes Flatpak itself says no installed app uses, as "id/branch". Flatpak has no
/// dry run for this, so this asks it to uninstall them and answers "no" at its prompt.
fn flatpak_unused(user: bool) -> Vec<String> {
    let Ok(mut child) = Command::new("flatpak")
        .args(["uninstall", "--unused", if user { "--user" } else { "--system" }])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"n\n");
    }
    let Ok(out) = child.wait_with_output() else { return Vec::new() };
    parse_flatpak_unused(&String::from_utf8_lossy(&out.stdout))
}

/// Rows like " 1.\t   \torg.gnome.Platform\t51\tr" from Flatpak's list of changes.
/// Only trusted when Flatpak went on to ask for confirmation.
fn parse_flatpak_unused(text: &str) -> Vec<String> {
    if !text.contains("Proceed with these changes") {
        return Vec::new();
    }
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> =
                line.split('\t').map(str::trim).filter(|f| !f.is_empty()).collect();
            let number = fields.first()?.strip_suffix('.')?;
            if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let (id, branch) = (fields.get(1)?, fields.get(2)?);
            let ok = |s: &str| {
                !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            };
            (ok(id) && ok(branch)).then(|| format!("{id}/{branch}"))
        })
        .collect()
}

fn flatpak_unused_item(app: &str, user: bool) -> Option<Leftover> {
    let refs = flatpak_unused(user);
    if refs.is_empty() {
        return None;
    }
    // Sizes by "id/branch", from refs like "org.gnome.Platform/x86_64/51".
    let mut sizes = std::collections::HashMap::new();
    for line in command_lines(
        "flatpak",
        &["list", "--runtime", if user { "--user" } else { "--system" }, "--columns=ref,size"],
    )
    .unwrap_or_default()
    {
        let mut cols = line.splitn(2, '\t');
        let (Some(r), Some(size)) = (cols.next(), cols.next()) else { continue };
        let parts: Vec<&str> = r.split('/').collect();
        if let [id, _arch, branch] = parts[..] {
            sizes.insert(format!("{id}/{branch}"), scan::parse_size(size).unwrap_or(0));
        }
    }
    let size = refs.iter().filter_map(|r| sizes.get(r)).sum();
    let mut ids: Vec<&str> = refs.iter().map(|r| r.split('/').next().unwrap_or(r)).collect();
    ids.dedup();
    Some(Leftover {
        kind: Kind::FlatpakUnused { user, refs: refs.clone() },
        app: app.to_string(),
        size,
        reason: format!(
            "Shared parts Flatpak apps run on, which no installed app needs now ({}). \
             Removed like “flatpak uninstall --unused”{}",
            examples(&ids),
            if user { "" } else { ". Needs your password" }
        ),
        suggested: false,
    })
}

/// "a, b, c, d, …": the first four, for reasons.
fn examples(names: &[&str]) -> String {
    let mut text = names.iter().take(4).copied().collect::<Vec<_>>().join(", ");
    if names.len() > 4 {
        text.push_str(", …");
    }
    text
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
    Ok(remove::parse_removals(&String::from_utf8_lossy(&out.stdout)))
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
    let mut pkgs: Vec<String> = scan::dpkg_status()
        .into_iter()
        .filter(|(_, info)| info.only_config)
        .map(|(pkg, _)| pkg)
        .filter(|p| !remove::is_protected(p) && !p.starts_with("linux-"))
        .collect();
    pkgs.sort();
    pkgs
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
    // Look again: an app may have been installed since the list was made.
    let in_use = items.iter().any(|i| matches!(i.kind, Kind::Path(_))).then(InUse::now);

    for item in items {
        match &item.kind {
            Kind::Path(path) => {
                if !is_cleanable(path) {
                    errors.push(format!("{}: not in a folder this app cleans", appimage::tilde(path)));
                } else if in_use.as_ref().is_none_or(|now| now.uses(path)) {
                    errors.push(format!(
                        "{}: an installed app may be using it now, so it was kept",
                        appimage::tilde(path)
                    ));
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
            Kind::SnapRevisions(revs) => {
                // Only versions that are still old copies right now, never the one in use.
                let now = old_snap_revisions();
                let still: Vec<_> = revs.iter().filter(|r| now.contains(r)).cloned().collect();
                if still.len() < revs.len() {
                    errors.push("Some old snap versions changed since you looked and were kept".into());
                }
                if let Err(e) = remove_snap_revisions(&still) {
                    errors.push(e);
                }
            }
            Kind::FlatpakUnused { user, refs } => {
                // Only if Flatpak would still remove exactly these.
                if sorted(&flatpak_unused(*user)) != sorted(refs) {
                    errors.push(
                        "Unused Flatpak runtimes: the list changed since you looked, so they were kept"
                            .into(),
                    );
                    continue;
                }
                let out = Command::new("flatpak")
                    .args(["uninstall", "--unused", "--noninteractive", "-y"])
                    .arg(if *user { "--user" } else { "--system" })
                    .env("LC_ALL", "C")
                    .stdin(Stdio::null())
                    .output();
                match out {
                    Ok(out) if out.status.success() => {}
                    Ok(out) => errors.push(format!(
                        "Removing unused Flatpak runtimes failed: {}",
                        String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("unknown error")
                    )),
                    Err(e) => errors.push(format!("Couldn't run flatpak: {e}")),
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

/// Removes old snap versions with one password prompt: one shell runs `snap remove
/// --revision` for each pair, which are passed as arguments, never as part of the script.
fn remove_snap_revisions(revs: &[(String, String)]) -> Result<(), String> {
    if revs.is_empty() {
        return Ok(());
    }
    const SCRIPT: &str = "status=0; while [ $# -ge 2 ]; do \
        /usr/bin/snap remove --revision=\"$2\" \"$1\" || status=1; shift 2; done; exit $status";
    let mut cmd = Command::new("pkexec");
    cmd.args(["/bin/sh", "-c", SCRIPT, "sh"]).env("LC_ALL", "C");
    for (name, rev) in revs {
        cmd.args([name, rev]);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) if out.status.code() == Some(126) => {
            Err("Old snap versions: password prompt closed, so they were kept".into())
        }
        Ok(out) => Err(format!(
            "Removing old snap versions failed: {}",
            String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("unknown error")
        )),
        Err(e) => Err(format!("Couldn't run snap: {e}")),
    }
}

fn sorted(list: &[String]) -> Vec<String> {
    let mut list = list.to_vec();
    list.sort();
    list.dedup();
    list
}

/// What is installed right now, to check that a leftover is still a leftover.
struct InUse {
    names: HashSet<String>,
    /// None when Flatpak or Snap can't be asked: then their data stays.
    flatpaks: Option<HashSet<String>>,
    snaps: Option<HashSet<String>>,
}

impl InUse {
    fn now() -> Self {
        InUse {
            names: installed_names(),
            flatpaks: installed_flatpaks(),
            snaps: installed_snaps(),
        }
    }

    /// The same rules that made the list. Unsure counts as in use.
    fn uses(&self, path: &Path) -> bool {
        let home = glib::home_dir();
        let name = file_name(path);
        let listed = |ids: &Option<HashSet<String>>| ids.as_ref().is_none_or(|i| i.contains(&name));
        if path.starts_with(home.join(".var/app")) {
            listed(&self.flatpaks)
        } else if path.starts_with(home.join("snap")) {
            listed(&self.snaps)
        } else {
            let name = name.to_lowercase();
            // ~/.name was matched without its dot.
            let bare = if path.parent() == Some(home.as_path()) {
                name.strip_prefix('.').unwrap_or(&name)
            } else {
                &name
            };
            self.names.contains(bare)
        }
    }
}

/// How much the checked items use, split by what happens to it: files in the Trash still
/// take up space until it's emptied.
pub fn selection_summary<'a>(checked: impl Iterator<Item = &'a Leftover>) -> String {
    let (mut any, mut trash, mut freed) = (false, 0, 0);
    for item in checked {
        any = true;
        if item.is_permanent() {
            freed += item.size;
        } else {
            trash += item.size;
        }
    }
    let size = glib::format_size;
    match (trash > 0, freed > 0) {
        _ if !any => "Nothing is checked".into(),
        (true, true) => format!(
            "Frees {} now, and {} more when you empty the Trash",
            size(freed),
            size(trash)
        ),
        (true, false) => format!("Frees {} when you empty the Trash", size(trash)),
        (false, true) => format!("Frees {} now", size(freed)),
        (false, false) => "The checked items use almost no space".into(),
    }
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

    #[test]
    fn anything_removed_for_good_starts_unchecked() {
        let purge = apt_purge("Foo", "foo");
        assert!(purge.is_permanent() && !purge.suggested);
    }

    #[test]
    fn reinstalled_apps_keep_their_files() {
        let home = glib::home_dir();
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<HashSet<_>>();
        let now = InUse {
            names: set(&["foo"]),
            flatpaks: Some(set(&["org.example.App"])),
            snaps: Some(set(&["firefox"])),
        };
        for path in [".config/foo", ".cache/Foo", ".foo", ".var/app/org.example.App", "snap/firefox"] {
            assert!(now.uses(&home.join(path)), "{path} is in use");
        }
        for path in [".config/bar", ".bar", ".var/app/org.example.Other", "snap/foo"] {
            assert!(!now.uses(&home.join(path)), "{path} is a leftover");
        }
        // No answer from Flatpak or Snap means keep.
        let unknown = InUse { names: set(&[]), flatpaks: None, snaps: None };
        assert!(unknown.uses(&home.join(".var/app/org.example.Other")));
        assert!(unknown.uses(&home.join("snap/foo")));
    }

    #[test]
    fn summary_separates_trash_from_freed_space() {
        let mut file = path_leftover("Foo", "/nonexistent".into(), "", true);
        file.size = 2_000_000;
        let mut runtime = apt_purge("Foo", "foo");
        runtime.size = 3_000_000;
        let text = |items: &[&Leftover]| {
            selection_summary(items.iter().copied()).replace('\u{a0}', " ")
        };
        assert_eq!(text(&[]), "Nothing is checked");
        assert_eq!(text(&[&file]), "Frees 2.0 MB when you empty the Trash");
        assert_eq!(text(&[&runtime]), "Frees 3.0 MB now");
        assert_eq!(
            text(&[&file, &runtime]),
            "Frees 3.0 MB now, and 2.0 MB more when you empty the Trash"
        );
    }

    #[test]
    fn finds_old_snap_versions() {
        let text = "Name      Version   Rev    Tracking       Publisher   Notes\n\
                    core24    20261022  2307   latest/stable  canonical** base,disabled\n\
                    core24    20261106  2322   latest/stable  canonical** base\n\
                    firefox   140.0     9303   latest/stable  mozilla**   disabled\n\
                    hello     1.0       x1     latest/stable  someone     disabled\n\
                    weird;rm  1.0       12     latest/stable  someone     disabled\n";
        assert_eq!(
            parse_snap_list(text),
            vec![("core24".into(), "2307".into()), ("firefox".into(), "9303".into())]
        );
    }

    #[test]
    fn reads_flatpak_unused_list() {
        let text = "\n\n 1.\t   \torg.gnome.Platform\t51\tr\n 2.\t   \torg.gnome.Platform.Locale\t51\tr\n\n\
                    Proceed with these changes to the user installation? [Y/n]: n\n";
        assert_eq!(parse_flatpak_unused(text), vec!["org.gnome.Platform/51", "org.gnome.Platform.Locale/51"]);
        // Without Flatpak's confirmation question, the output isn't trusted.
        assert!(parse_flatpak_unused(" 1.\t\torg.gnome.Platform\t51\tr\n").is_empty());
        assert!(parse_flatpak_unused("Nothing unused to uninstall\n").is_empty());
    }

    #[test]
    fn reads_every_installed_snap() {
        let text = "Name              Version  Rev  Tracking       Publisher   Notes\n\
                    core24            20261106 2322 latest/stable  canonical** base\n\
                    firefox           140.0    9400 latest/stable  mozilla**   -\n\
                    firmware-updater  0+git    293  latest/stable  canonical** -\n";
        let names = parse_snap_names(text).unwrap();
        assert_eq!(names.len(), 3);
        assert!(names.contains("firmware-updater") && !names.contains("Name"));
        // An unknown format means no answer, never "nothing is installed".
        assert!(parse_snap_names("something else\nfirefox 1 2\n").is_none());
        assert!(parse_snap_names("").is_none());
    }
}
