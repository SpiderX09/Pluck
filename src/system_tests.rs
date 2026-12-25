//! Real uninstalls with the real apt and dpkg, on the private package database that
//! tests/uninstall-test.sh sets up. Run that script; on their own these are skipped.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::history;
use crate::leftovers::{self, Kind, Leftover};
use crate::remove::{self, Failure};
use crate::scan::{self, AppEntry, Source};

fn root() -> PathBuf {
    let root = std::env::var_os("PLUCK_TEST_ROOT").expect("run tests/uninstall-test.sh");
    // Never let these touch the real system.
    let apt = std::env::var("APT_CONFIG").expect("APT_CONFIG");
    let db = std::env::var("DPKG_ADMINDIR").expect("DPKG_ADMINDIR");
    let home = std::env::var("HOME").expect("HOME");
    for path in [&apt, &db, &home] {
        assert!(path.starts_with(root.to_str().unwrap()), "{path} is not the test's own");
    }
    root.into()
}

fn apt(args: &[&str]) {
    let out = Command::new("apt-get").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "apt-get {args:?}\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn app(source: Source, package: &str) -> AppEntry {
    AppEntry {
        name: package.into(),
        icon: None,
        desktop_file: None,
        source,
        package: Some(package.into()),
        appimage: None,
        size: None,
        size_bytes: 0,
        essential: false,
        user_install: true,
        wm_class: None,
        exec_name: None,
        ..Default::default()
    }
}

fn installed(pkg: &str) -> bool {
    scan::dpkg_status().get(pkg).is_some_and(|info| !info.only_config)
}

fn quiet(_: &str) {}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn uninstall_clean_up_and_bring_back() {
    let root = root();
    apt(&["install", "-y", "pluck-t-app"]);
    let config = root.join("home/.config/pluck-t-app");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("settings"), "mine").unwrap();

    // Uninstall, with progress.
    let entry = app(Source::Apt, "pluck-t-app");
    let preview = remove::preview(&entry).unwrap();
    assert_eq!(preview.packages, ["pluck-t-app"]);
    let said = std::cell::RefCell::new(Vec::new());
    let result = remove::uninstall(&entry, &preview.packages, &|s| said.borrow_mut().push(s.to_string()));
    assert!(result.is_ok());
    assert!(!installed("pluck-t-app") && installed("pluck-t-lib"));
    assert!(said.borrow().iter().any(|s| s == "Removing pluck-t-app"), "{said:?}");

    // Everything it left is found; only the file that goes to the Trash is checked.
    let found = leftovers::after_uninstall(&entry, &preview.packages);
    let has = |kind: &Kind| found.iter().find(|l| l.kind == *kind).expect("not found");
    assert!(has(&Kind::Path(config.clone())).suggested);
    assert!(!has(&Kind::AptPurge("pluck-t-app".into())).suggested);
    let unused = has(&Kind::AptAutoremove(vec!["pluck-t-lib".into()]));
    assert!(!unused.suggested);
    assert_eq!(unused.details[0].0, "pluck-t-lib");

    let done = leftovers::clean(&found, &quiet);
    assert!(done.errors.is_empty(), "{:?}", done.errors);
    assert_eq!(done.trashed, [config.display().to_string()]);
    assert_eq!(done.gone.len(), 2, "{:?}", done.gone);
    assert!(!config.exists() && !installed("pluck-t-lib"));
    assert!(!root.join("etc/pluck-t-app.conf").exists());

    // The cleanup can be undone from the history.
    let saved = history::Entry::cleanup("pluck-t-app", done.trashed, done.gone);
    history::add(&saved).unwrap();
    let saved = history::load().remove(0);
    assert_eq!(saved.trash.len(), 1);
    assert!(remove::reinstall(&saved, &quiet).is_ok());
    assert_eq!(fs::read_to_string(config.join("settings")).unwrap(), "mine");

    // Reinstalling would remove a package that conflicts: refused, nothing changes.
    apt(&["install", "-y", "pluck-t-rival"]);
    let saved = history::Entry::new(Source::Apt, "app", preview.packages, false, None);
    match remove::reinstall(&saved, &quiet) {
        Err(Failure::Error(msg)) => assert!(msg.contains("pluck-t-rival"), "{msg}"),
        _ => panic!("the conflict was not refused"),
    }
    assert!(installed("pluck-t-rival") && !installed("pluck-t-app"));
    apt(&["remove", "-y", "pluck-t-rival"]);
    assert!(remove::reinstall(&saved, &quiet).is_ok());
    assert!(installed("pluck-t-app"));

    // Installed again after the list was made: its files stay.
    let stale: Vec<Leftover> =
        found.into_iter().filter(|l| matches!(l.kind, Kind::Path(_))).collect();
    let done = leftovers::clean(&stale, &quiet);
    assert!(done.trashed.is_empty() && done.errors.len() == 1);
    assert!(config.exists());
    apt(&["purge", "-y", "pluck-t-app", "pluck-t-lib"]);
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn a_batch_that_fails_halfway_is_reported_truthfully() {
    root();
    apt(&["install", "-y", "pluck-t-rival", "pluck-t-stuck"]);
    let apps = [app(Source::Apt, "pluck-t-stuck"), app(Source::Apt, "pluck-t-rival")];
    let plan = remove::preview_batch(&apps).unwrap();
    let outcome = remove::uninstall_batch(&plan, &quiet);
    for (app, result) in &outcome.results {
        assert_eq!(result.is_ok(), !installed(app.package.as_deref().unwrap()), "{}", app.name);
    }
    assert!(installed("pluck-t-stuck"), "it should have refused");
    assert_eq!(outcome.problems.len(), 1);
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn system_packages_are_refused() {
    root();
    apt(&["install", "-y", "gdm3", "pluck-t-core"]);
    // The login screen depends on it.
    let base = app(Source::Apt, "pluck-t-base");
    let preview = remove::preview(&base).unwrap();
    assert_eq!(preview.blocked, ["gdm3"]);
    assert!(remove::uninstall(&base, &preview.packages, &quiet).is_err());
    assert!(installed("pluck-t-base") && installed("gdm3"));
    // Marked essential. apt may already refuse the dry run.
    let core = app(Source::Apt, "pluck-t-core");
    if let Ok(preview) = remove::preview(&core) {
        assert_eq!(preview.blocked, ["pluck-t-core"]);
    }
    assert!(remove::uninstall(&core, &["pluck-t-core".into()], &quiet).is_err());
    assert!(installed("pluck-t-core"));
    apt(&["remove", "-y", "gdm3", "pluck-t-base"]);
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn only_the_unused_architecture_is_removed() {
    root();
    let foreign = format!("pluck-t-dual:{}", std::env::var("PLUCK_TEST_ARCH").unwrap());
    apt(&["install", "-y", "pluck-t-dual", &foreign]);
    let out = Command::new("apt-mark").args(["auto", &foreign]).output().unwrap();
    assert!(out.status.success());

    let unused = leftovers::orphans()
        .into_iter()
        .find(|l| matches!(l.kind, Kind::AptAutoremove(_)))
        .expect("not offered");
    assert_eq!(unused.kind, Kind::AptAutoremove(vec![foreign.clone()]));
    let done = leftovers::clean(&[unused], &quiet);
    assert!(done.errors.is_empty(), "{:?}", done.errors);
    assert_eq!(done.gone, std::slice::from_ref(&foreign));
    assert!(installed("pluck-t-dual") && !installed(&foreign));
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn flatpak_data_stays_while_another_copy_is_installed() {
    let root = root();
    let id = "org.example.PluckTest";
    let data = root.join("home/.var/app").join(id);
    fs::create_dir_all(&data).unwrap();
    let removed = app(Source::Flatpak, id);
    let offered = || {
        leftovers::after_uninstall(&removed, &[]).iter().any(|l| l.kind == Kind::Path(data.clone()))
    };
    fs::write(root.join("flatpaks"), format!("{id}\n")).unwrap();
    assert!(!offered());
    fs::write(root.join("flatpaks"), "").unwrap();
    assert!(offered());
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn a_flatpak_that_changed_after_confirming_is_kept() {
    let root = root();
    let app = app(Source::Flatpak, "org.example.Changing");
    let set = |refs: &str| fs::write(root.join("refs"), refs).unwrap();
    let calls = || fs::read_to_string(root.join("flatpak-calls")).unwrap();

    set("org.example.Changing/x86_64/stable\n");
    let approved = remove::preview(&app).unwrap().packages;
    set("org.example.Changing/x86_64/beta\n");
    assert!(remove::uninstall(&app, &approved, &quiet).is_err());
    set("");
    assert!(remove::uninstall(&app, &approved, &quiet).is_err());
    assert_eq!(calls(), "", "flatpak was asked to remove something");

    set("org.example.Changing/x86_64/stable\n");
    assert!(remove::uninstall(&app, &approved, &quiet).is_ok());
    assert_eq!(
        calls(),
        "uninstall --noninteractive --user org.example.Changing/x86_64/stable\n"
    );
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn appimages_come_back_exactly() {
    let root = root();
    let make = |name: &str| {
        let file = root.join("home/Applications").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, [b"\x7fELF\x02\x01\x01\x00AI\x02".as_slice(), name.as_bytes()].concat())
            .unwrap();
        file
    };
    let trash = root.join("home/.local/share/Trash");

    // With its launcher.
    let file = make("Sketch.AppImage");
    let launcher = root.join("home/.local/share/applications/sketch.desktop");
    fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    let text = format!("[Desktop Entry]\nType=Application\nName=S\nExec={}\n", file.display());
    fs::write(&launcher, &text).unwrap();
    let remove = |file: &PathBuf| {
        let app = AppEntry { appimage: Some(file.clone()), ..app(Source::AppImage, "x") };
        let packages = remove::preview(&app).unwrap().packages;
        assert!(remove::uninstall(&app, &packages, &quiet).is_ok());
        history::add(&history::Entry::new(Source::AppImage, "x", packages, true, None)).unwrap();
        history::load().remove(0)
    };
    let entry = remove(&file);
    assert_eq!(entry.packages.len(), 2);
    assert!(entry.trash.iter().all(|t| !t.is_empty()), "{:?}", entry.trash);
    assert!(!file.exists() && !launcher.exists());
    assert!(remove::reinstall(&entry, &quiet).is_ok());
    assert_eq!(fs::read_to_string(&launcher).unwrap(), text);

    // A name with everything that is special in the history file.
    let odd = make("odd\t\\t \n%20 é\x1f.AppImage");
    let entry = remove(&odd);
    assert!(!odd.exists());
    assert!(remove::reinstall(&entry, &quiet).is_ok());
    assert!(fs::read(&odd).unwrap().ends_with("é\x1f.AppImage".as_bytes()));

    // The Trash is emptied, then a new file with the same name is trashed: the old entry
    // must not bring back the new file.
    let old = remove(&file);
    fs::remove_dir_all(&trash).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let file = make("Sketch.AppImage");
    let new = remove(&file);
    assert!(remove::reinstall(&old, &quiet).is_err());
    assert!(!file.exists(), "the wrong copy was restored");
    assert!(remove::reinstall(&new, &quiet).is_ok());
    assert!(file.exists());
}

#[test]
#[ignore = "run tests/uninstall-test.sh"]
fn a_history_that_cannot_be_written_is_an_error() {
    let root = root();
    let file = root.join("home/.local/share/pluck/history.tsv");
    let aside = root.join("aside");
    let had = fs::rename(&file, &aside).is_ok();
    fs::create_dir_all(&file).unwrap();
    let entry = history::Entry::new(Source::Apt, "x", vec!["x".into()], false, None);
    assert!(history::add(&entry).is_err());
    fs::remove_dir(&file).unwrap();
    if had {
        fs::rename(&aside, &file).unwrap();
    }
}

/// Run by tests/flatpak-test.sh, with one app installed both for the user and system-wide.
#[test]
#[ignore = "run tests/flatpak-test.sh"]
fn real_flatpak_removes_only_the_chosen_copy() {
    let root = PathBuf::from(std::env::var_os("PLUCK_TEST_ROOT").expect("run the script"));
    for var in ["HOME", "FLATPAK_USER_DIR", "FLATPAK_SYSTEM_DIR"] {
        assert!(PathBuf::from(std::env::var_os(var).unwrap()).starts_with(&root), "{var}");
    }
    let id = "org.example.PluckTiny";
    let copies = || -> Vec<AppEntry> {
        scan::scan_apps().into_iter().filter(|a| a.package.as_deref() == Some(id)).collect()
    };
    let data = root.join("home/.var/app").join(id);
    fs::create_dir_all(&data).unwrap();

    let both = copies();
    assert_eq!(both.len(), 2, "{both:?}");
    assert!(both.iter().all(|a| !a.also_from.is_empty()));
    let mine = both.iter().find(|a| a.user_install).unwrap();
    let approved = remove::preview(mine).unwrap().packages;
    assert_eq!(approved.len(), 1);
    assert!(approved[0].starts_with(id) && approved[0].ends_with("/stable"), "{approved:?}");

    // Replaced by another branch after confirming: kept.
    let flatpak = |args: &[&str]| {
        let out = Command::new("flatpak").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?} {}", String::from_utf8_lossy(&out.stderr));
    };
    let install = ["--user", "install", "--no-deps", "--noninteractive", "-y", "tiny"];
    let beta = format!("{id}//beta");
    flatpak(&["--user", "uninstall", "--noninteractive", &approved[0]]);
    flatpak(&[&install[..], &[&beta]].concat());
    assert!(remove::uninstall(mine, &approved, &quiet).is_err());
    assert_eq!(copies().len(), 2);
    // With both branches there, Pluck can't know which one is meant.
    // By the exact name, as reinstalling from the history does.
    flatpak(&[&install[..], &[&approved[0]]].concat());
    assert!(remove::preview(mine).is_err_and(|e| e.contains("beta")));
    flatpak(&["--user", "uninstall", "--noninteractive", &beta]);

    // Now for real. The copy for all users and the shared data stay.
    assert_eq!(remove::flatpak_origin(mine).as_deref(), Some("tiny"));
    assert!(remove::uninstall(mine, &approved, &quiet).is_ok());
    let left = leftovers::after_uninstall(mine, &approved);
    assert!(!left.iter().any(|l| l.kind == Kind::Path(data.clone())), "{left:?}");
    let list = Command::new("flatpak")
        .args(["list", "--app", "--columns=application,installation"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&list.stdout).trim(), format!("{id}\tsystem"));
}
