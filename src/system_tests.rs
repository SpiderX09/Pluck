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
    assert_eq!(history::load()[0], saved);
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
