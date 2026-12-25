//! Finds the apps installed on this system and works out where each one came from.
//!
//! Runs on a background thread: everything here returns plain data (no GTK objects).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use gtk::glib;

use crate::appimage;
use crate::command;
use crate::leftovers;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Source {
    Apt,
    Flatpak,
    Snap,
    AppImage,
    #[default]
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

#[derive(Debug, Clone, Default)]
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
    pub version: Option<String>,
    /// One line about the app, from its launcher.
    pub comment: Option<String>,
    /// Where else the same app is installed from, e.g. "Snap".
    pub also_from: Vec<String>,
}

const GROUP: &str = "Desktop Entry";

impl AppEntry {
    /// Where it's installed from, e.g. "Snap" or "Flatpak, for you only".
    pub fn place(&self) -> String {
        match self.source {
            Source::Flatpak if self.user_install => "Flatpak, for you only".into(),
            Source::Flatpak => "Flatpak, for all users".into(),
            source => source.label().into(),
        }
    }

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
    let flatpaks = flatpak_list();
    let snaps = snap_versions();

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
                        app.version = info.version.clone();
                    }
                } else if let Some(file) = app.appimage.clone() {
                    app.source = Source::AppImage;
                    app.package = Some(appimage::tilde(&file));
                    app.set_size(fs::metadata(&file).map(|m| m.len()).unwrap_or(0));
                    app.user_install = file.starts_with(glib::home_dir());
                }
            }
            Source::Flatpak => {
                let copy = app
                    .package
                    .as_ref()
                    .and_then(|id| flatpaks.get(&(id.clone(), app.user_install)));
                if let Some((version, bytes)) = copy {
                    app.set_size(*bytes);
                    app.version = version.clone();
                }
            }
            Source::Snap => {
                let bytes = app.package.as_deref().map(snap_size).unwrap_or(0);
                app.set_size(bytes);
                app.version = app.package.as_ref().and_then(|name| snaps.get(name)).cloned();
            }
            Source::Apt | Source::AppImage => {}
        }
    }

    // A Flatpak app installed both for the user and system-wide has two launchers with one
    // ID, and only the user's was found. List the other copy too.
    let hidden: Vec<AppEntry> = apps
        .iter()
        .filter(|a| a.source == Source::Flatpak && a.user_install)
        .filter_map(|app| {
            let (version, bytes) = flatpaks.get(&(app.package.clone()?, false))?;
            let file = app.desktop_file.as_ref()?.file_name()?;
            let mut copy = AppEntry {
                user_install: false,
                desktop_file: Some(
                    Path::new("/var/lib/flatpak/exports/share/applications").join(file),
                ),
                version: version.clone(),
                ..app.clone()
            };
            copy.set_size(*bytes);
            Some(copy)
        })
        .collect();
    apps.extend(hidden);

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
            ..Default::default()
        });
    }

    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    mark_duplicates(&mut apps);
    apps
}

/// Fills in `also_from` for apps installed more than once.
fn mark_duplicates(apps: &mut [AppEntry]) {
    let ids: Vec<HashSet<String>> = apps.iter().map(short_ids).collect();
    let found: Vec<Vec<String>> = apps
        .iter()
        .enumerate()
        .map(|(i, app)| {
            let mut places: Vec<String> = apps
                .iter()
                .enumerate()
                .filter(|(j, other)| *j != i && is_same_app(app, &ids[i], other, &ids[*j]))
                .map(|(_, other)| other.place())
                .collect();
            places.sort();
            places.dedup();
            places
        })
        .collect();
    for (app, places) in apps.iter_mut().zip(found) {
        app.also_from = places;
    }
}

/// Same name on screen, and some ID in common: many different apps are just called
/// "Calculator". One package with several launchers is not a duplicate.
fn is_same_app(a: &AppEntry, a_ids: &HashSet<String>, b: &AppEntry, b_ids: &HashSet<String>) -> bool {
    let same_package =
        a.source == b.source && a.package == b.package && a.user_install == b.user_install;
    a.source != Source::Other
        && b.source != Source::Other
        && !same_package
        && a.name.to_lowercase() == b.name.to_lowercase()
        && !a_ids.is_disjoint(b_ids)
}

/// Short IDs an app goes by, lowercased: "org.mozilla.firefox" → "firefox".
fn short_ids(app: &AppEntry) -> HashSet<String> {
    let last = |id: &str| id.rsplit('.').next().unwrap_or(id).to_lowercase();
    let mut ids = HashSet::new();
    match app.source {
        // The path of the file; its name says more.
        Source::AppImage => {
            if let Some(stem) = app.appimage.as_ref().and_then(|f| f.file_stem()) {
                let stem = stem.to_string_lossy();
                ids.insert(stem.split(['-', '_']).next().unwrap_or(&stem).to_lowercase());
            }
        }
        _ => ids.extend(app.package.as_deref().map(|p| last(bare_name(p)))),
    }
    if app.source != Source::Snap
        && let Some(stem) = app.desktop_file.as_ref().and_then(|f| f.file_stem())
    {
        ids.insert(last(&stem.to_string_lossy()));
    }
    ids.extend(app.wm_class.as_deref().map(last));
    ids.extend(
        app.exec_name.as_deref().filter(|e| !leftovers::is_wrapper(e)).map(str::to_lowercase),
    );
    ids.remove("");
    ids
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
        // Only AppImage launchers have this; for the others it's looked up later.
        version: kf.string(GROUP, "X-AppImage-Version").ok().map(|s| s.to_string()),
        comment: kf
            .locale_string(GROUP, "Comment", None)
            .ok()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty()),
        also_from: Vec::new(),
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
    let Ok(out) = command::ask(Command::new("dpkg-query").arg("-S").args(paths)) else {
        return map;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.starts_with("diversion ") {
            continue;
        }
        let Some((pkgs, path)) = line.split_once(": ") else { continue };
        // "pkg-a, pkg-b: path" when shared; "pkg:amd64" on multi-arch.
        let pkg = pkgs.split(", ").next().unwrap_or(pkgs);
        map.insert(PathBuf::from(path), without_native_arch(pkg, native_arch()).to_string());
    }
    map
}

/// This system's main architecture, e.g. "amd64".
fn native_arch() -> &'static str {
    static ARCH: OnceLock<String> = OnceLock::new();
    ARCH.get_or_init(|| {
        command::ask(Command::new("dpkg").arg("--print-architecture"))
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|arch| !arch.is_empty())
            .unwrap_or_else(|| {
                match std::env::consts::ARCH {
                    "x86_64" => "amd64",
                    "aarch64" => "arm64",
                    other => other,
                }
                .into()
            })
    })
}

/// "libc6:amd64" → "libc6" on amd64, but "libc6:i386" stays: it's a different package.
/// This is how apt itself prints names.
fn without_native_arch<'a>(pkg: &'a str, native: &str) -> &'a str {
    match pkg.split_once(':') {
        Some((name, arch)) if arch == native || arch == "all" => name,
        _ => pkg,
    }
}

/// The package name with no architecture: "libc6:i386" → "libc6".
pub fn bare_name(pkg: &str) -> &str {
    pkg.split(':').next().unwrap_or(pkg)
}

pub struct DebInfo {
    pub size_kib: u64,
    pub essential: bool,
    pub version: Option<String>,
    /// Removed, but its system settings are still there ("rc").
    pub only_config: bool,
}

/// Every apt package dpkg has files or settings of. Named the way apt prints them:
/// "libc6", or "libc6:i386" for another architecture.
pub fn dpkg_status() -> HashMap<String, DebInfo> {
    // dpkg's own variable for using another database; the uninstall tests set it.
    let dir = std::env::var_os("DPKG_ADMINDIR").unwrap_or_else(|| "/var/lib/dpkg".into());
    let text = fs::read_to_string(Path::new(&dir).join("status")).unwrap_or_default();
    parse_dpkg_status(&text, native_arch())
}

fn parse_dpkg_status(text: &str, native: &str) -> HashMap<String, DebInfo> {
    let mut map = HashMap::new();
    for para in text.split("\n\n") {
        let (mut name, mut arch, mut size_kib, mut essential, mut state) =
            (None, native, 0, false, "");
        let mut version = None;
        for line in para.lines() {
            if let Some(v) = line.strip_prefix("Package: ") {
                name = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("Architecture: ") {
                arch = v.trim();
            } else if let Some(v) = line.strip_prefix("Version: ") {
                version = Some(v.trim().to_string());
            } else if let Some(v) = line.strip_prefix("Installed-Size: ") {
                size_kib = v.trim().parse().unwrap_or(0);
            } else if line == "Essential: yes" || line == "Priority: required" {
                essential = true;
            } else if let Some(v) = line.strip_prefix("Status: ") {
                state = v.trim().rsplit(' ').next().unwrap_or("");
            }
        }
        if let Some(name) = name
            && !state.is_empty()
            && state != "not-installed"
        {
            let name = without_native_arch(&format!("{name}:{arch}"), native).to_string();
            let only_config = state == "config-files";
            map.insert(name, DebInfo { size_kib, essential, version, only_config });
        }
    }
    map
}

/// (Flatpak app ID, installed for the user only) → version and size in bytes.
type Flatpaks = HashMap<(String, bool), (Option<String>, u64)>;

fn flatpak_list() -> Flatpaks {
    command::ask(
        Command::new("flatpak")
            .args(["list", "--app", "--columns=application,installation,version,size"]),
    )
    .map(|out| parse_flatpak_list(&String::from_utf8_lossy(&out.stdout)))
    .unwrap_or_default()
}

fn parse_flatpak_list(text: &str) -> Flatpaks {
    text.lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
            let [id, installation, version, size] = cols[..] else { return None };
            let version = (!version.is_empty()).then(|| version.to_string());
            Some((
                (id.to_string(), installation == "user"),
                (version, parse_size(size).unwrap_or(0)),
            ))
        })
        .collect()
}

/// Snap name → version.
fn snap_versions() -> HashMap<String, String> {
    let Ok(out) = command::ask(Command::new("snap").arg("list")) else {
        return HashMap::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            Some((cols.next()?.to_string(), cols.next()?.to_string()))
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
    fn finds_the_same_app_from_two_places() {
        let app = |source, name: &str, package: &str, user_install| AppEntry {
            name: name.into(),
            source,
            package: Some(package.into()),
            user_install,
            ..Default::default()
        };
        let mut apps = [
            app(Source::Snap, "Firefox", "firefox", false),
            app(Source::Flatpak, "Firefox", "org.mozilla.firefox", true),
            app(Source::Flatpak, "Firefox", "org.mozilla.firefox", false),
            // Same name, different apps.
            app(Source::Apt, "Calculator", "gnome-calculator", false),
            app(Source::Flatpak, "Calculator", "org.example.Sums", true),
            // One package with two launchers.
            app(Source::Apt, "Office", "office", false),
            app(Source::Apt, "Office", "office", false),
        ];
        mark_duplicates(&mut apps);
        assert_eq!(apps[0].also_from, ["Flatpak, for all users", "Flatpak, for you only"]);
        assert_eq!(apps[1].also_from, ["Flatpak, for all users", "Snap"]);
        assert_eq!(apps[2].also_from, ["Flatpak, for you only", "Snap"]);
        assert!(apps[3..].iter().all(|a| a.also_from.is_empty()));
    }

    #[test]
    fn reads_both_copies_of_a_flatpak() {
        let list = parse_flatpak_list(
            "org.gnome.Weather\tuser\t49.0\t1.2\u{a0}MB\norg.gnome.Weather\tsystem\t\t2.0 MB\nodd line\n",
        );
        let weather = |user| &list[&("org.gnome.Weather".to_string(), user)];
        assert_eq!(*weather(true), (Some("49.0".into()), 1_200_000));
        assert_eq!(*weather(false), (None, 2_000_000));
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn keeps_other_architectures_apart() {
        let text = "Package: libfoo\nStatus: install ok installed\nArchitecture: amd64\nInstalled-Size: 10\n\n\
                    Package: libfoo\nStatus: deinstall ok config-files\nArchitecture: i386\nInstalled-Size: 20\n\n\
                    Package: data\nStatus: install ok installed\nArchitecture: all\n\n\
                    Package: broken\nStatus: deinstall reinstreq half-installed\nArchitecture: amd64\n\n\
                    Package: gone\nStatus: purge ok not-installed\nArchitecture: amd64\n";
        let debs = parse_dpkg_status(text, "amd64");
        assert_eq!((debs["libfoo"].size_kib, debs["libfoo"].only_config), (10, false));
        assert_eq!((debs["libfoo:i386"].size_kib, debs["libfoo:i386"].only_config), (20, true));
        assert!(debs.contains_key("data"));
        // Half removed is not gone.
        assert!(!debs["broken"].only_config);
        assert!(!debs.contains_key("gone"));
    }

    #[test]
    fn parses_flatpak_sizes() {
        assert_eq!(parse_size("1.2 GB"), Some(1_200_000_000));
        assert_eq!(parse_size("705.3\u{a0}kB"), Some(705_300));
        assert_eq!(parse_size("12 bytes"), Some(12));
        assert_eq!(parse_size("huge"), None);
    }
}
