//! Previews and performs uninstalls. Runs on a background thread.
//!
//! Safety rules:
//! - Always preview first (apt dry run), and show the user the exact list.
//! - Refuse if the list contains an essential/required package or one from PROTECTED.
//! - Right before removing, preview again and refuse if the list changed.

use std::process::Command;

use std::path::PathBuf;

use gtk::gio;
use gtk::prelude::*;

use crate::appimage;
use crate::command;
use crate::history;
use crate::leftovers;
use crate::scan::{self, AppEntry, Source};

/// Packages whose removal breaks booting, logging in or the desktop session,
/// even though apt doesn't mark them essential.
const PROTECTED: &[&str] = &[
    "apt", "dpkg", "sudo", "login", "init", "systemd", "systemd-sysv", "udev", "dbus",
    "dbus-broker", "polkitd", "pkexec", "policykit-1", "network-manager",
    // Login screens and sessions.
    "gdm3", "sddm", "lightdm", "ubuntu-session", "gnome-session", "gnome-session-bin",
    "gnome-shell", "mutter", "plasma-desktop", "plasma-workspace", "kwin-wayland",
    "kwin-x11", "xfce4-session", "cinnamon", "mate-session-manager",
    // Display servers and portals.
    "xwayland", "xserver-xorg-core", "xdg-desktop-portal", "xdg-desktop-portal-gnome",
    "xdg-desktop-portal-gtk", "xdg-desktop-portal-kde",
    // Boot.
    "shim-signed", "grub-common",
];
const PROTECTED_PREFIXES: &[&str] = &["linux-image-", "linux-modules-", "linux-generic", "grub-"];

/// Snaps the system itself runs on. Base snaps are named core, core22, core24, …
const PROTECTED_SNAPS: &[&str] = &["snapd", "bare", "snapd-desktop-integration", "prompting-client"];

pub struct Preview {
    /// What will be removed: apt package names (the chosen one first), the Flatpak app ID,
    /// the snap name, or for AppImages the full paths of the files moved to the Trash.
    pub packages: Vec<String>,
    pub freed: Option<String>,
    pub freed_bytes: u64,
    /// Protected packages the removal would take with it. Non-empty means refuse.
    pub blocked: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
pub enum Failure {
    /// The user closed the password prompt.
    Cancelled,
    Error(String),
    /// It's gone, or some of it is, but something went wrong. `removed` is what went.
    Partly { removed: Vec<String>, message: String },
}

pub fn preview(app: &AppEntry) -> Result<Preview, String> {
    match app.source {
        Source::Apt => apt_preview(package(app)?),
        Source::Flatpak => Ok(Preview {
            packages: vec![package(app)?.to_string()],
            freed: app.size.clone(),
            freed_bytes: app.size_bytes,
            blocked: Vec::new(),
            warnings: Vec::new(),
        }),
        Source::Snap => snap_preview(app),
        Source::AppImage => appimage_preview(app),
        Source::Other => Err("Uninstalling this kind of app isn't supported yet.".into()),
    }
}

/// Removes the app. `expected` is the package list the user approved. `say` gets short
/// texts about what is happening.
pub fn uninstall(app: &AppEntry, expected: &[String], say: &dyn Fn(&str)) -> Result<(), Failure> {
    match remove_app(app, expected, say) {
        // The command failed, but did it remove the app anyway?
        Err(Failure::Error(message)) if is_gone(app, expected) => {
            Err(Failure::Partly { removed: expected.to_vec(), message })
        }
        result => result,
    }
}

/// Whether apt or Snap no longer has the app. False when that can't be told.
fn is_gone(app: &AppEntry, packages: &[String]) -> bool {
    match app.source {
        Source::Apt => {
            let debs = scan::dpkg_status();
            // An empty list means dpkg couldn't be read, not that everything is gone.
            !debs.is_empty() && packages.iter().all(|p| debs.get(p).is_none_or(|i| i.only_config))
        }
        Source::Snap => leftovers::installed_snaps()
            .zip(app.package.as_ref())
            .is_some_and(|(all, name)| !all.contains(name)),
        _ => false,
    }
}

fn remove_app(app: &AppEntry, expected: &[String], say: &dyn Fn(&str)) -> Result<(), Failure> {
    match app.source {
        Source::Apt => {
            let pkg = package(app).map_err(Failure::Error)?;
            let now = apt_preview(pkg).map_err(Failure::Error)?;
            if !now.blocked.is_empty() || !same_set(&now.packages, expected) {
                return Err(Failure::Error(
                    "The list of packages to remove changed since you confirmed. \
                     Nothing was removed. Please try again."
                        .into(),
                ));
            }
            // apt-get -y also refuses essential packages on its own: a second safety net.
            run(
                apt_as_root(&["remove", "-y"]).arg(pkg),
                Via::Pkexec,
                say,
            )
        }
        Source::Flatpak => {
            let id = package(app).map_err(Failure::Error)?;
            let scope = if app.user_install { "--user" } else { "--system" };
            // Flatpak asks polkit itself for system installs.
            run(
                Command::new("flatpak").args(["uninstall", "--noninteractive", scope, id]),
                Via::Plain,
                say,
            )
        }
        Source::Snap => {
            let preview = snap_preview(app).map_err(Failure::Error)?;
            if !preview.blocked.is_empty() {
                return Err(Failure::Error("This snap is part of the system.".into()));
            }
            // Through pkexec: snapd only asks for a password itself when `snap` runs in a
            // terminal, so from a GUI it would just say "access denied".
            // No --terminate: if the app is open, snap refuses instead of killing it and
            // losing unsaved work.
            run(
                Command::new("pkexec").args([
                    "/usr/bin/snap",
                    "remove",
                    package(app).map_err(Failure::Error)?,
                ]),
                Via::Pkexec,
                say,
            )
        }
        Source::AppImage => {
            let now = appimage_preview(app).map_err(Failure::Error)?;
            if !same_set(&now.packages, expected) {
                return Err(Failure::Error(
                    "The list of files to remove changed since you confirmed. \
                     Nothing was removed. Please try again."
                        .into(),
                ));
            }
            // To the Trash, not deleted: the user can still restore it.
            let mut removed = Vec::new();
            let mut failed = Vec::new();
            for path in &now.packages {
                match gio::File::for_path(path).trash(None::<&gio::Cancellable>) {
                    Ok(()) => removed.push(path.clone()),
                    Err(e) => failed.push(format!("{path}: {}", e.message())),
                }
            }
            if failed.is_empty() {
                return Ok(());
            }
            let message = format!("Couldn't move these to the Trash:\n{}", failed.join("\n"));
            Err(if removed.is_empty() {
                Failure::Error(message)
            } else {
                Failure::Partly { removed, message }
            })
        }
        Source::Other => Err(Failure::Error(
            "Uninstalling this kind of app isn't supported yet.".into(),
        )),
    }
}

/// The AppImage file plus every launcher in ~/.local/share/applications that starts it.
fn appimage_preview(app: &AppEntry) -> Result<Preview, String> {
    let file = app.appimage.as_ref().ok_or("This app has no AppImage file.")?;
    let file = std::fs::canonicalize(file)
        .map_err(|_| format!("{} no longer exists.", appimage::tilde(file)))?;
    if !appimage::is_appimage(&file) {
        return Err(format!(
            "{} doesn't look like an AppImage any more. Nothing was removed.",
            appimage::tilde(&file)
        ));
    }

    let mut files: Vec<PathBuf> = vec![file.clone()];
    files.extend(appimage::user_launchers_for(&file));

    for path in &files {
        if !can_trash(path) {
            return Err(format!(
                "You don't have permission to move {} to the Trash. It's probably in a \
                 system folder; remove it with sudo in a terminal.",
                appimage::tilde(path)
            ));
        }
    }

    let mut warnings = Vec::new();
    if let Some(launcher) = &app.desktop_file
        && !files.contains(launcher)
        && !launcher.starts_with(gtk::glib::home_dir())
    {
        warnings.push(format!(
            "Its launcher {} is in a system folder and stays. Remove it with sudo if you \
             want it gone.",
            launcher.display()
        ));
    }

    Ok(Preview {
        packages: files.iter().map(|p| p.display().to_string()).collect(),
        freed: app.size.clone(),
        freed_bytes: app.size_bytes,
        blocked: Vec::new(),
        warnings,
    })
}

fn can_trash(path: &std::path::Path) -> bool {
    gio::File::for_path(path)
        .query_info(
            "access::can-trash",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            None::<&gio::Cancellable>,
        )
        .is_ok_and(|info| info.boolean("access::can-trash"))
}

fn snap_preview(app: &AppEntry) -> Result<Preview, String> {
    let name = package(app)?;
    // Confirms it's installed (and that snapd is running).
    let out = command::ask(Command::new("snap").args(["list", name]))
        .map_err(|e| format!("Couldn't run snap: {e}"))?;
    if !out.status.success() {
        return Err(tail(&String::from_utf8_lossy(&out.stderr)));
    }

    let mut warnings = Vec::new();
    if name == "snap-store" {
        warnings.push(
            "App Center is how Ubuntu installs apps. To get it back later, run \
             “sudo snap install snap-store” in a terminal."
                .to_string(),
        );
    }
    Ok(Preview {
        packages: vec![name.to_string()],
        freed: app.size.clone(),
        freed_bytes: app.size_bytes,
        blocked: if is_protected_snap(name) { vec![name.to_string()] } else { Vec::new() },
        warnings,
    })
}

fn is_protected_snap(name: &str) -> bool {
    PROTECTED_SNAPS.contains(&name)
        || name
            .strip_prefix("core")
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
}

/// The package name or app ID, checked so it can't be mistaken for a command option.
fn package(app: &AppEntry) -> Result<&str, String> {
    let name = app.package.as_deref().ok_or("This app has no package name.")?;
    if app.source == Source::Apt { valid_apt_name(name) } else { valid_name(name) }
}

/// Like valid_name, but may end in an architecture: "libc6:i386".
fn valid_apt_name(name: &str) -> Result<&str, String> {
    let (pkg, arch) = name.split_once(':').unwrap_or((name, "all"));
    let arch_ok = !arch.is_empty()
        && arch.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if arch_ok && valid_name(pkg).is_ok() {
        Ok(name)
    } else {
        Err(format!("Unexpected package name: {name}"))
    }
}

fn valid_name(name: &str) -> Result<&str, String> {
    let ok = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-._".contains(c));
    if ok {
        Ok(name)
    } else {
        Err(format!("Unexpected package name: {name}"))
    }
}

/// Several apps checked together, ready to remove in one go.
pub struct BatchPlan {
    /// Each app with its own preview (for display and history).
    pub items: Vec<(AppEntry, Preview)>,
    /// Everything apt will remove for all the apt apps together.
    pub apt_all: Vec<String>,
    pub freed_bytes: u64,
    pub warnings: Vec<String>,
}

/// Previews every app, then all apt apps in one dry run: removing two packages together
/// can take more than removing each alone. Refuses the whole batch if anything is protected.
pub fn preview_batch(apps: &[AppEntry]) -> Result<BatchPlan, String> {
    let mut items = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for app in apps {
        let p = preview(app).map_err(|e| format!("{}: {e}", app.name))?;
        if !p.blocked.is_empty() {
            return Err(format!(
                "{} can't be uninstalled: removing it would also remove packages your \
                 system needs ({}). Nothing was removed.",
                app.name,
                p.blocked.join(", ")
            ));
        }
        warnings.extend(p.warnings.iter().cloned());
        items.push((app.clone(), p));
    }

    let apt_pkgs: Vec<&str> = apps
        .iter()
        .filter(|a| a.source == Source::Apt)
        .map(package)
        .collect::<Result<_, _>>()?;
    let mut freed_bytes: u64 = items
        .iter()
        .filter(|(a, _)| a.source != Source::Apt)
        .map(|(_, p)| p.freed_bytes)
        .sum();
    let mut apt_all = Vec::new();
    if !apt_pkgs.is_empty() {
        let together = apt_preview_many(&apt_pkgs)?;
        if !together.blocked.is_empty() {
            return Err(format!(
                "Removing these apps together would also remove packages your system needs \
                 ({}). Nothing was removed.",
                together.blocked.join(", ")
            ));
        }
        warnings.extend(together.warnings);
        freed_bytes += together.freed_bytes;
        apt_all = together.packages;
    }
    warnings.sort();
    warnings.dedup();
    Ok(BatchPlan { items, apt_all, freed_bytes, warnings })
}

/// What a batch uninstall really did.
#[derive(Default)]
pub struct BatchOutcome {
    pub results: Vec<(AppEntry, Result<(), Failure>)>,
    /// What went wrong, once for each command that failed.
    pub problems: Vec<String>,
}

impl BatchOutcome {
    /// Records one command's result for all its apps. A failed command may still have
    /// removed some of them, so `gone` checks each one.
    fn add(
        &mut self,
        apps: &[&(AppEntry, Preview)],
        result: Result<(), Failure>,
        gone: impl Fn(&AppEntry, &Preview) -> bool,
    ) {
        let mut some_gone = false;
        for (app, preview) in apps {
            let result = match &result {
                Err(Failure::Error(_)) if gone(app, preview) => {
                    some_gone = true;
                    Ok(())
                }
                Err(Failure::Error(_)) => {
                    Err(Failure::Error("It's still installed.".into()))
                }
                other => other.clone(),
            };
            self.results.push((app.clone(), result));
        }
        if let Err(Failure::Error(msg)) = result {
            self.problems.push(if some_gone {
                format!("Not everything went well:\n{msg}")
            } else {
                msg
            });
        }
    }
}

/// Removes everything in the plan: one password prompt for all apt apps, one for all
/// snaps. Returns each app's result. `say` gets short texts about what is happening.
pub fn uninstall_batch(plan: &BatchPlan, say: &dyn Fn(&str)) -> BatchOutcome {
    let of = |source: Source| -> Vec<&(AppEntry, Preview)> {
        plan.items.iter().filter(|(a, _)| a.source == source).collect()
    };
    let mut outcome = BatchOutcome::default();

    let step = |n: usize, what: &str| {
        say(&format!("Removing {n} {what}{}", if n == 1 { "" } else { "s" }));
    };

    let apt = of(Source::Apt);
    if !apt.is_empty() {
        step(apt.len(), "apt app");
        let result = (|| {
            let names: Vec<&str> =
                apt.iter().map(|(a, _)| package(a)).collect::<Result<_, _>>().map_err(Failure::Error)?;
            let now = apt_preview_many(&names).map_err(Failure::Error)?;
            if !now.blocked.is_empty() || !same_set(&now.packages, &plan.apt_all) {
                return Err(Failure::Error(
                    "The list of packages to remove changed since you confirmed. \
                     Nothing was removed. Please try again."
                        .into(),
                ));
            }
            run(apt_as_root(&["remove", "-y"]).args(&names), Via::Pkexec, say)
        })();
        outcome.add(&apt, result, |app, preview| is_gone(app, &preview.packages));
    }

    let snaps = of(Source::Snap);
    if !snaps.is_empty() {
        step(snaps.len(), "snap");
        let result = (|| {
            let mut names = Vec::new();
            for (app, _) in &snaps {
                let p = snap_preview(app).map_err(Failure::Error)?;
                if !p.blocked.is_empty() {
                    return Err(Failure::Error(format!("{} is part of the system.", app.name)));
                }
                names.push(package(app).map_err(Failure::Error)?.to_string());
            }
            let mut cmd = Command::new("pkexec");
            cmd.args(["/usr/bin/snap", "remove"]).args(&names);
            run(&mut cmd, Via::Pkexec, say)
        })();
        outcome.add(&snaps, result, |app, preview| is_gone(app, &preview.packages));
    }

    for (app, p) in of(Source::Flatpak).into_iter().chain(of(Source::AppImage)) {
        say(&format!("Removing {}", app.name));
        outcome.results.push((app.clone(), uninstall(app, &p.packages, say)));
    }
    outcome
}

/// The Flatpak remote an app came from ("flathub"), so it can be reinstalled from there.
pub fn flatpak_origin(app: &AppEntry) -> Option<String> {
    if app.source != Source::Flatpak {
        return None;
    }
    let scope = if app.user_install { "--user" } else { "--system" };
    let out = command::ask(
        Command::new("flatpak").args(["info", "--show-origin", scope, package(app).ok()?]),
    )
    .ok()?;
    let origin = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !origin.is_empty()).then_some(origin)
}

/// Installs again what an uninstall removed, or restores files from the Trash.
pub fn reinstall(entry: &history::Entry, say: &dyn Fn(&str)) -> Result<(), Failure> {
    if entry.is_in_trash() {
        return restore(entry);
    }
    let names = entry
        .packages
        .iter()
        .map(|p| {
            if entry.source == Source::Apt { valid_apt_name(p) } else { valid_name(p) }
                .map(str::to_string)
        })
        .collect::<Result<Vec<_>, _>>();
    match entry.source {
        Source::Apt => {
            let names = names.map_err(Failure::Error)?;
            let missing = not_downloadable(&names);
            if !missing.is_empty() {
                return Err(Failure::Error(format!(
                    "{} can't be downloaded again: no software source offers {}. It was \
                     probably installed from a .deb file; install that file again instead.",
                    missing.join(", "),
                    if missing.len() == 1 { "it" } else { "them" }
                )));
            }
            // Something installed since then may conflict with it. Installing would remove
            // that without asking, so check first.
            let conflicts = removed_by_install(&names).map_err(Failure::Error)?;
            if !conflicts.is_empty() {
                return Err(Failure::Error(format!(
                    "Installing it again would remove {}. Nothing was changed. If you want \
                     that, run “sudo apt install {}” in a terminal.",
                    conflicts.join(", "),
                    names.join(" ")
                )));
            }
            // --no-remove: apt itself stops if that changed since the check.
            run(apt_as_root(&["install", "-y", "--no-remove"]).args(&names), Via::Pkexec, say)
        }
        Source::Snap => {
            let names = names.map_err(Failure::Error)?;
            let mut cmd = Command::new("pkexec");
            cmd.args(["/usr/bin/snap", "install"]).args(&names);
            run(&mut cmd, Via::Pkexec, say)
        }
        Source::Flatpak => {
            let names = names.map_err(Failure::Error)?;
            let scope = if entry.user_install { "--user" } else { "--system" };
            let mut cmd = Command::new("flatpak");
            cmd.args(["install", "--noninteractive", "-y", scope]);
            if let Some(origin) = &entry.origin {
                cmd.arg(valid_name(origin).map_err(Failure::Error)?);
            }
            cmd.args(&names);
            run(&mut cmd, Via::Plain, say)
        }
        Source::AppImage | Source::Other => Err(Failure::Error("Can't reinstall this kind of app.".into())),
    }
}

/// Packages apt would remove to install these, from a dry run.
fn removed_by_install(names: &[String]) -> Result<Vec<String>, String> {
    let out = command::ask(Command::new("apt-get").args(["-s", "install"]).args(names))
        .map_err(|e| format!("Couldn't run apt-get: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(tail(&format!("{stdout}{}", String::from_utf8_lossy(&out.stderr))));
    }
    Ok(parse_removals(&stdout))
}

/// Package names an apt-get dry run would remove or purge:
/// "Remv nautilus [1:50.2.2-0ubuntu0.2]" → "nautilus". Packages of another architecture
/// keep it ("libc6:i386"), so they are never mixed up with this system's own.
pub fn parse_removals(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("Remv ").or_else(|| l.strip_prefix("Purg ")))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(String::from)
        .collect()
}

/// Packages apt has no download for ("Candidate: (none)"), e.g. ones installed from a .deb.
fn not_downloadable(names: &[String]) -> Vec<String> {
    let Ok(out) = command::ask(Command::new("apt-cache").arg("policy").args(names)) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    names
        .iter()
        .filter(|name| {
            // Each package's block starts with "name:" at the start of a line.
            let header = format!("{name}:");
            let block = text
                .split_inclusive('\n')
                .skip_while(|l| l.trim_end() != header)
                .skip(1)
                .take_while(|l| l.starts_with(' '))
                .collect::<String>();
            !block.lines().any(|l| {
                l.trim().strip_prefix("Candidate:").is_some_and(|c| c.trim() != "(none)")
            })
        })
        .cloned()
        .collect()
}

/// Moves an entry's files back from the Trash. If only some can be moved, the history
/// entry keeps the others.
fn restore(entry: &history::Entry) -> Result<(), Failure> {
    let trash = gtk::glib::user_data_dir().join("Trash");
    let (restored, errors) = restore_from_trash(&trash, &entry.packages, entry.time);
    if errors.is_empty() {
        return Ok(());
    }
    let message = errors.join("\n");
    if restored.is_empty() {
        return Err(Failure::Error(message));
    }
    let left = history::Entry {
        packages: entry.packages.iter().filter(|p| !restored.contains(p)).cloned().collect(),
        ..entry.clone()
    };
    if let Err(e) = history::replace(entry, &left) {
        eprintln!("Couldn't update the history: {e}");
    }
    Err(Failure::Partly { removed: restored, message })
}

/// Moves files back to where they were. If the Trash has several copies of one, takes the
/// one trashed closest to `time`. Returns the paths restored, and what went wrong.
fn restore_from_trash(
    trash: &std::path::Path,
    originals: &[String],
    time: i64,
) -> (Vec<String>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(trash.join("info")) else {
        return (Vec::new(), vec!["Your Trash is empty or can't be read.".into()]);
    };
    let infos: Vec<(PathBuf, String, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let info = e.path();
            let text = std::fs::read_to_string(&info).ok()?;
            let path = text.lines().find_map(|l| l.strip_prefix("Path="))?;
            let path = gtk::glib::Uri::unescape_string(path, None::<&str>)?.to_string();
            let away = text
                .lines()
                .find_map(|l| l.strip_prefix("DeletionDate="))
                .and_then(|date| {
                    let local = gtk::glib::TimeZone::local();
                    gtk::glib::DateTime::from_iso8601(date.trim(), Some(&local)).ok()
                })
                .map_or(u64::MAX, |date| date.to_unix().abs_diff(time));
            Some((info, path, away))
        })
        .collect();

    let mut restored = Vec::new();
    let mut errors = Vec::new();
    for original in originals {
        let target = std::path::Path::new(original);
        if target.symlink_metadata().is_ok() {
            errors.push(format!("{}: something is already there", appimage::tilde(target)));
            continue;
        }
        let closest =
            infos.iter().filter(|(_, path, _)| path == original).min_by_key(|(_, _, away)| *away);
        let Some((info, _, _)) = closest else {
            errors.push(format!("{}: not in the Trash any more", appimage::tilde(target)));
            continue;
        };
        let stored = trash.join("files").join(info.file_stem().unwrap_or_default());
        let moved = target
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| std::fs::rename(&stored, target));
        match moved {
            Ok(()) => {
                let _ = std::fs::remove_file(info);
                restored.push(original.clone());
            }
            Err(e) => errors.push(format!("{}: {e}", appimage::tilde(target))),
        }
    }
    (restored, errors)
}

fn apt_preview(pkg: &str) -> Result<Preview, String> {
    apt_preview_many(&[pkg])
}

/// One apt dry run for several packages at once.
fn apt_preview_many(pkgs: &[&str]) -> Result<Preview, String> {
    let out = command::ask(Command::new("apt-get").args(["-s", "remove"]).args(pkgs))
        .map_err(|e| format!("Couldn't run apt-get: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(tail(&format!("{stdout}{}", String::from_utf8_lossy(&out.stderr))));
    }

    let mut packages = parse_removals(&stdout);
    if packages.is_empty() {
        return Err(format!("apt found nothing to remove for {}.", pkgs.join(", ")));
    }
    // Chosen packages first, then the ones they take along.
    packages.sort_by_key(|p| (!pkgs.contains(&p.as_str()), p.clone()));

    let debs = scan::dpkg_status();
    let freed_kib: u64 = packages
        .iter()
        .filter_map(|p| debs.get(p))
        .map(|info| info.size_kib)
        .sum();
    let blocked: Vec<String> = packages
        .iter()
        .filter(|p| debs.get(*p).is_some_and(|info| info.essential) || is_protected(p))
        .cloned()
        .collect();

    let mut warnings = Vec::new();
    for meta in packages.iter().filter(|p| is_desktop_metapackage(p)) {
        warnings.push(format!(
            "This also removes {meta}, a package that only groups other packages together. \
             Your system keeps working, but check carefully before running “apt autoremove” \
             later: it may offer to remove many packages."
        ));
    }

    Ok(Preview {
        packages,
        freed: (freed_kib > 0).then(|| gtk::glib::format_size(freed_kib * 1024).to_string()),
        freed_bytes: freed_kib * 1024,
        blocked,
        warnings,
    })
}

pub fn is_protected(pkg: &str) -> bool {
    let pkg = scan::bare_name(pkg);
    PROTECTED.contains(&pkg) || PROTECTED_PREFIXES.iter().any(|p| pkg.starts_with(p))
}

/// ubuntu-desktop, ubuntu-desktop-minimal, kubuntu-desktop, …
fn is_desktop_metapackage(pkg: &str) -> bool {
    ["-desktop", "-desktop-minimal", "-desktop-full"]
        .iter()
        .any(|suffix| pkg.ends_with(suffix))
}

fn same_set(a: &[String], b: &[String]) -> bool {
    let mut a = a.to_vec();
    let mut b = b.to_vec();
    a.sort();
    b.sort();
    a == b
}

/// How a command gets root, which decides how a closed password prompt shows up.
#[derive(Clone, Copy, PartialEq)]
enum Via {
    Pkexec,
    Plain,
}

/// apt-get through pkexec, which clears the environment: so it's set again here. English
/// output, because the progress texts are read from it.
pub fn apt_as_root(args: &[&str]) -> Command {
    let mut cmd = Command::new("pkexec");
    cmd.args(["/usr/bin/env", "DEBIAN_FRONTEND=noninteractive", "LC_ALL=C.UTF-8"])
        .arg("/usr/bin/apt-get")
        .args(args);
    cmd
}

fn run(cmd: &mut Command, via: Via, say: &dyn Fn(&str)) -> Result<(), Failure> {
    let (status, output) = command::change(cmd, &|line| {
        if let Some(text) = command::progress_line(line) {
            say(&text);
        }
    })
    .map_err(|e| Failure::Error(format!("Couldn't start the command: {e}")))?;
    match status.code() {
        Some(0) => Ok(()),
        // pkexec: 126 = the user dismissed the password prompt.
        Some(126) if via == Via::Pkexec => Err(Failure::Cancelled),
        Some(127) if via == Via::Pkexec => Err(Failure::Error(
            "Couldn't ask for your password: no polkit authentication agent is running.".into(),
        )),
        _ => Err(Failure::Error(tail(&output))),
    }
}

/// The last few non-empty lines of command output, for error messages.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_session_and_kernel() {
        assert!(is_protected("ubuntu-session"));
        assert!(is_protected("gdm3"));
        assert!(is_protected("linux-image-7.0.0-48-generic"));
        assert!(!is_protected("gnome-calculator"));
    }

    #[test]
    fn spots_packages_with_no_download() {
        let missing = not_downloadable(&["v2rayn".into(), "gnome-calculator".into()]);
        // Only meaningful on a system like the author's; skip elsewhere.
        if std::path::Path::new("/var/lib/dpkg/info/gnome-calculator.list").exists() {
            assert!(!missing.contains(&"gnome-calculator".to_string()));
        }
        assert!(not_downloadable(&["no-such-package-xyz".into()]).len() == 1);
    }

    fn batch_item(name: &str) -> (AppEntry, Preview) {
        let app = AppEntry {
            name: name.into(),
            icon: None,
            desktop_file: None,
            source: Source::Snap,
            package: Some(name.into()),
            appimage: None,
            size: None,
            size_bytes: 0,
            essential: false,
            user_install: false,
            wm_class: None,
            exec_name: None,
            ..Default::default()
        };
        let preview = Preview {
            packages: vec![name.into()],
            freed: None,
            freed_bytes: 0,
            blocked: Vec::new(),
            warnings: Vec::new(),
        };
        (app, preview)
    }

    #[test]
    fn failed_batch_reports_what_was_really_removed() {
        let (a, b) = (batch_item("gone"), batch_item("kept"));
        let mut outcome = BatchOutcome::default();
        outcome.add(&[&a, &b], Err(Failure::Error("snap failed".into())), |app, _| app.name == "gone");
        assert!(outcome.results[0].1.is_ok());
        assert!(matches!(outcome.results[1].1, Err(Failure::Error(_))));
        assert!(outcome.problems[0].contains("snap failed"));

        // A closed password prompt means nothing ran.
        let mut outcome = BatchOutcome::default();
        outcome.add(&[&a], Err(Failure::Cancelled), |_, _| true);
        assert!(matches!(outcome.results[0].1, Err(Failure::Cancelled)));
        assert!(outcome.problems.is_empty());
    }

    #[test]
    fn restores_the_right_copy_from_the_trash() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("pluck-trash-{}", std::process::id()));
        let trash = dir.join("Trash");
        fs::create_dir_all(trash.join("info")).unwrap();
        let target = dir.join("home/.config/my app").display().to_string();
        let put = |name: &str, date: &str| {
            fs::create_dir_all(trash.join("files").join(name)).unwrap();
            fs::write(trash.join("files").join(name).join("which"), name).unwrap();
            let path = target.replace(' ', "%20");
            let info = format!("[Trash Info]\nPath={path}\nDeletionDate={date}\n");
            fs::write(trash.join("info").join(format!("{name}.trashinfo")), info).unwrap();
        };
        put("my app", "2026-12-01T10:00:00");
        put("my app.2", "2026-12-20T10:00:00");
        let time = gtk::glib::DateTime::from_local(2026, 12, 1, 10, 0, 5.0).unwrap().to_unix();

        let wanted = [target.clone(), dir.join("never trashed").display().to_string()];
        let (restored, errors) = restore_from_trash(&trash, &wanted, time);
        assert_eq!(restored, std::slice::from_ref(&target));
        assert_eq!(errors.len(), 1);
        assert_eq!(fs::read_to_string(format!("{target}/which")).unwrap(), "my app");
        assert!(!trash.join("info/my app.trashinfo").exists());

        // Never overwrites what is there now.
        let (restored, errors) = restore_from_trash(&trash, &[target], time);
        assert!(restored.is_empty() && errors[0].contains("already there"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dry_run_keeps_the_architecture() {
        let text = "Reading package lists...\n\
                    Remv wine32:i386 [9.0]\nPurg libfoo [1.0]\nInst other (2.0)\n";
        assert_eq!(parse_removals(text), vec!["wine32:i386", "libfoo"]);
        assert!(is_protected("systemd:i386"));
        assert!(valid_apt_name("wine32:i386").is_ok());
        for bad in ["wine32:", "wine32:i386:x", "-o:i386", "a:--purge b"] {
            assert!(valid_apt_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn protects_system_snaps() {
        assert!(is_protected_snap("snapd"));
        assert!(is_protected_snap("core"));
        assert!(is_protected_snap("core24"));
        assert!(!is_protected_snap("firefox"));
        assert!(!is_protected_snap("corekeeper"));
    }

    #[test]
    fn spots_desktop_metapackages() {
        assert!(is_desktop_metapackage("ubuntu-desktop-minimal"));
        assert!(is_desktop_metapackage("kubuntu-desktop"));
        assert!(!is_desktop_metapackage("xdg-desktop-portal-gnome"));
    }

    #[test]
    fn rejects_option_like_names() {
        let mut app = AppEntry {
            name: "x".into(),
            icon: None,
            desktop_file: Some("/x.desktop".into()),
            source: Source::Apt,
            package: Some("--purge".into()),
            appimage: None,
            size: None,
            size_bytes: 0,
            essential: false,
            user_install: false,
            wm_class: None,
            exec_name: None,
            ..Default::default()
        };
        assert!(package(&app).is_err());
        app.package = Some("gnome-calculator".into());
        assert!(package(&app).is_ok());
        app.package = Some("org.gnome.Calculator".into());
        assert!(package(&app).is_ok());
    }
}
