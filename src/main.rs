mod appimage;
mod leftovers;
mod remove;
mod scan;

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use scan::{AppEntry, Source};

// Placeholder until the app has a real name.
const APP_ID: &str = "io.github.uninstaller.Uninstaller";
const APP_NAME: &str = "Uninstaller";

fn main() -> glib::ExitCode {
    // `--list`: print what the scanner finds, no window. Handy for debugging.
    if std::env::args().any(|a| a == "--list") {
        for a in scan::scan_apps() {
            println!(
                "{:<8} {:<40} {:<45} {:>10}{}",
                a.source.label(),
                a.name,
                a.package.as_deref().unwrap_or("-"),
                a.size.as_deref().unwrap_or("-"),
                if a.essential { "  [system]" } else { "" },
            );
        }
        return glib::ExitCode::SUCCESS;
    }
    // `--leftovers`: print leftovers of apps removed earlier. Read-only.
    if std::env::args().any(|a| a == "--leftovers") {
        for l in leftovers::orphans() {
            println!(
                "[{}] {:<55} {:>10}  {} ({})",
                if l.suggested { "x" } else { " " },
                l.title(),
                glib::format_size(l.size),
                l.app,
                l.reason,
            );
        }
        return glib::ExitCode::SUCCESS;
    }

    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_window);
    app.run()
}

/// Widgets the handlers need to reach.
struct Ui {
    window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    list: gtk::ListBox,
    stack: gtk::Stack,
    toasts: adw::ToastOverlay,
    search_entry: gtk::SearchEntry,
    /// Lowercased "name package source" per row, in list order, for search.
    haystacks: RefCell<Vec<String>>,
}

fn build_window(app: &adw::Application) {
    let title = adw::WindowTitle::new(APP_NAME, "Scanning…");
    let search_button = gtk::ToggleButton::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Search")
        .build();
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    header.pack_end(&search_button);
    let leftovers_button = gtk::Button::builder()
        .icon_name("edit-clear-all-symbolic")
        .tooltip_text("Find leftovers of removed apps")
        .build();
    header.pack_start(&leftovers_button);

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Search apps")
        .hexpand(true)
        .build();
    let search_bar = gtk::SearchBar::builder()
        .child(
            &adw::Clamp::builder()
                .maximum_size(600)
                .child(&search_entry)
                .build(),
        )
        .build();
    search_bar.connect_entry(&search_entry);
    search_button
        .bind_property("active", &search_bar, "search-mode-enabled")
        .bidirectional()
        .build();

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .valign(gtk::Align::Start)
        .css_classes(["boxed-list"])
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(
            &adw::Clamp::builder()
                .maximum_size(800)
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .child(&list)
                .build(),
        )
        .build();
    let loading = adw::StatusPage::builder()
        .title("Scanning installed apps…")
        .child(&adw::Spinner::new())
        .build();
    let no_results = adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title("No apps found")
        .description("Try a different search")
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&loading, Some("loading"));
    stack.add_named(&scrolled, Some("list"));
    stack.add_named(&no_results, Some("empty"));

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&search_bar);
    toolbar.set_content(Some(&toasts));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .default_width(720)
        .default_height(640)
        .content(&toolbar)
        .build();
    search_bar.set_key_capture_widget(Some(&window));

    let ui = Rc::new(Ui {
        window,
        title,
        list,
        stack,
        toasts,
        search_entry,
        haystacks: RefCell::new(Vec::new()),
    });

    ui.list.set_filter_func({
        let ui = Rc::downgrade(&ui);
        move |row| {
            let Some(ui) = ui.upgrade() else { return true };
            let query = ui.search_entry.text().to_lowercase();
            ui.haystacks
                .borrow()
                .get(row.index() as usize)
                .is_some_and(|h| h.contains(query.trim()))
        }
    });
    ui.search_entry.connect_search_changed({
        let ui = Rc::downgrade(&ui);
        move |_| {
            if let Some(ui) = ui.upgrade() {
                apply_filter(&ui);
            }
        }
    });

    leftovers_button.connect_clicked({
        let ui = ui.clone();
        move |button| {
            let ui = ui.clone();
            let button = button.clone();
            glib::spawn_future_local(async move {
                button.set_sensitive(false);
                let found = gio::spawn_blocking(leftovers::orphans)
                    .await
                    .unwrap_or_default();
                button.set_sensitive(true);
                if found.is_empty() {
                    ui.toasts.add_toast(adw::Toast::new("No leftovers found"));
                } else {
                    offer_cleanup(
                        &ui,
                        "Leftovers of Removed Apps",
                        "These belong to apps that are no longer installed.",
                        found,
                    )
                    .await;
                }
            });
        }
    });

    ui.window.present();
    load_apps(&ui);
}

/// Scans on a worker thread so the window never freezes, then fills the list.
fn load_apps(ui: &Rc<Ui>) {
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let apps = gio::spawn_blocking(scan::scan_apps)
            .await
            .unwrap_or_default();

        ui.title.set_subtitle(&format!("{} apps", apps.len()));
        ui.list.remove_all();
        *ui.haystacks.borrow_mut() = apps
            .iter()
            .map(|a| {
                format!(
                    "{} {} {}",
                    a.name,
                    a.package.as_deref().unwrap_or(""),
                    a.source.label()
                )
                .to_lowercase()
            })
            .collect();
        for app in apps {
            ui.list.append(&make_row(&ui, app));
        }
        apply_filter(&ui);
    });
}

fn apply_filter(ui: &Ui) {
    ui.list.invalidate_filter();
    let query = ui.search_entry.text().to_lowercase();
    let any = ui
        .haystacks
        .borrow()
        .iter()
        .any(|h| h.contains(query.trim()));
    ui.stack
        .set_visible_child_name(if any { "list" } else { "empty" });
}

fn make_row(ui: &Rc<Ui>, app: AppEntry) -> adw::ActionRow {
    let mut subtitle = app.source.label().to_string();
    if let Some(pkg) = &app.package {
        subtitle.push_str(" · ");
        subtitle.push_str(pkg);
    }
    if app.essential {
        subtitle.push_str(" · system package");
    }

    let row = adw::ActionRow::builder()
        .title(&app.name)
        .subtitle(&subtitle)
        .use_markup(false)
        .build();

    let icon = match &app.icon {
        Some(icon) if icon.starts_with('/') => gtk::Image::from_file(icon),
        Some(icon) => gtk::Image::from_icon_name(icon),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    icon.set_pixel_size(32);
    icon.add_css_class("lowres-icon");
    row.add_prefix(&icon);

    if let Some(size) = &app.size {
        let label = gtk::Label::builder()
            .label(size)
            .css_classes(["dim-label", "numeric"])
            .build();
        row.add_suffix(&label);
    }

    let button = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let (sensitive, tooltip) = match app.source {
        _ if app.essential => (false, "System package: can't be uninstalled".to_string()),
        Source::Apt | Source::Flatpak | Source::Snap | Source::AppImage => {
            (true, format!("Uninstall {}", app.name))
        }
        Source::Other => (false, "Unknown source: can't be uninstalled here".to_string()),
    };
    button.set_sensitive(sensitive);
    button.set_tooltip_text(Some(&tooltip));
    // A disabled button shows no tooltip, so put the reason on the row too.
    if !sensitive {
        row.set_tooltip_text(Some(&tooltip));
    }
    button.connect_clicked({
        let ui = ui.clone();
        move |_| start_uninstall(&ui, app.clone())
    });
    row.add_suffix(&button);
    row
}

/// Preview → confirm → remove → refresh.
fn start_uninstall(ui: &Rc<Ui>, app: AppEntry) {
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        // While the dry run runs, stop clicks on other rows.
        ui.list.set_sensitive(false);
        let preview = gio::spawn_blocking({
            let app = app.clone();
            move || remove::preview(&app)
        })
        .await
        .unwrap_or_else(|_| Err("The preview crashed.".into()));
        ui.list.set_sensitive(true);

        let preview = match preview {
            Ok(p) => p,
            Err(msg) => {
                show_error(&ui, &format!("Couldn't Check {}", app.name), &msg).await;
                return;
            }
        };

        if !preview.blocked.is_empty() {
            show_error(
                &ui,
                &format!("Can't Uninstall {}", app.name),
                &format!(
                    "Removing it would also remove packages your system needs to start \
                     or to log in: {}.\n\nNothing was removed.",
                    preview.blocked.join(", ")
                ),
            )
            .await;
            return;
        }

        if !confirm(&ui, &app, &preview).await {
            return;
        }

        let progress = adw::AlertDialog::builder()
            .heading(format!("Uninstalling {}…", app.name))
            .body("Enter your password if asked.")
            .extra_child(&adw::Spinner::builder().height_request(32).build())
            .can_close(false)
            .build();
        progress.present(Some(&ui.window));

        let result = gio::spawn_blocking({
            let app = app.clone();
            let expected = preview.packages.clone();
            move || remove::uninstall(&app, &expected)
        })
        .await
        .unwrap_or_else(|_| Err(remove::Failure::Error("The uninstall crashed.".into())));
        progress.force_close();

        match result {
            Ok(()) => {
                let done = match app.source {
                    Source::AppImage => format!("{} was moved to the Trash", app.name),
                    _ => format!("{} was uninstalled", app.name),
                };
                ui.toasts.add_toast(adw::Toast::new(&done));
                load_apps(&ui);

                let found = gio::spawn_blocking({
                    let app = app.clone();
                    let removed = preview.packages.clone();
                    move || leftovers::after_uninstall(&app, &removed)
                })
                .await
                .unwrap_or_default();
                if !found.is_empty() {
                    offer_cleanup(
                        &ui,
                        &format!("Clean Up After {}?", app.name),
                        &format!("{} left these behind.", app.name),
                        found,
                    )
                    .await;
                }
            }
            Err(remove::Failure::Cancelled) => {
                ui.toasts.add_toast(adw::Toast::new("Uninstall cancelled"));
            }
            Err(remove::Failure::Error(msg)) => {
                show_error(&ui, &format!("Couldn't Uninstall {}", app.name), &msg).await;
                // Part of it may have gone; show the real state.
                load_apps(&ui);
            }
        }
    });
}

/// Shows exactly what will be removed. Returns true if the user chose Uninstall.
async fn confirm(ui: &Ui, app: &AppEntry, preview: &remove::Preview) -> bool {
    let freed = preview
        .freed
        .as_ref()
        .map(|s| format!(", freeing about {s}"))
        .unwrap_or_default();

    let mut body = match app.source {
        Source::AppImage => format!(
            "{} will be moved to the Trash, so you can still restore {}. {}",
            if preview.packages.len() == 1 { "This file" } else { "These files" },
            if preview.packages.len() == 1 { "it" } else { "them" },
            preview
                .freed
                .as_ref()
                .map(|s| format!("Empty the Trash to free about {s}."))
                .unwrap_or_default()
        ),
        Source::Flatpak => format!(
            "The Flatpak app will be removed from the {} installation{freed}. \
             Shared runtimes are kept.",
            if app.user_install { "user" } else { "system" }
        ),
        Source::Snap => format!(
            "The snap will be removed, including the older versions it keeps{freed}. \
             Shared runtimes are kept. Close the app first if it's open.\n\n\
             Its settings and data in ~/snap are removed too, but Snap saves a copy \
             first, so you can bring them back later with “snap restore”."
        ),
        _ if preview.packages.len() == 1 => {
            format!("This package will be removed{freed}:")
        }
        _ => format!(
            "These {} packages will be removed{freed}. The others depend on {}:",
            preview.packages.len(),
            preview.packages[0]
        ),
    };
    if app.source != Source::Snap {
        body.push_str("\n\nYour personal files and settings are kept.");
    }
    for warning in &preview.warnings {
        body.push_str("\n\n⚠ ");
        body.push_str(warning);
    }

    let packages = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for pkg in &preview.packages {
        let shown = match app.source {
            Source::AppImage => appimage::tilde(std::path::Path::new(pkg)),
            _ => pkg.clone(),
        };
        packages.append(
            &adw::ActionRow::builder()
                .title(&shown)
                .use_markup(false)
                .css_classes(["monospace"])
                .build(),
        );
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(240)
        .child(&packages)
        .build();

    let dialog = adw::AlertDialog::builder()
        .heading(format!("Uninstall {}?", app.name))
        .body(body)
        .extra_child(&scrolled)
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", "Cancel"), ("uninstall", "Uninstall")]);
    dialog.set_response_appearance("uninstall", adw::ResponseAppearance::Destructive);

    dialog.choose_future(Some(&ui.window)).await == "uninstall"
}

/// Lets the user pick leftovers to clean up, then cleans the chosen ones.
async fn offer_cleanup(ui: &Ui, heading: &str, intro: &str, items: Vec<leftovers::Leftover>) {
    let suggested: u64 = items.iter().filter(|i| i.suggested).map(|i| i.size).sum();
    let mut body = format!(
        "{intro} Checked items will be moved to the Trash, so you can still restore them."
    );
    if items.iter().any(|i| matches!(i.kind, leftovers::Kind::AptPurge(_))) {
        body.push_str(" System settings are removed with “apt purge” and need your password.");
    }
    if items.iter().any(|i| !i.suggested) {
        body.push_str(
            "\n\nUnchecked items only share the app's name. Check them only if you're sure \
             they belong to it.",
        );
    }
    if suggested > 0 {
        body.push_str(&format!(
            "\n\nThe checked items use {}.",
            glib::format_size(suggested)
        ));
    }

    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .default_response("keep")
        .close_response("keep")
        .build();
    dialog.add_responses(&[("keep", "Keep All"), ("clean", "Clean Up")]);
    dialog.set_response_appearance("clean", adw::ResponseAppearance::Destructive);

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let mut checks = Vec::new();
    for item in &items {
        let check = gtk::CheckButton::builder()
            .active(item.suggested)
            .valign(gtk::Align::Center)
            .build();
        let subtitle = if item.size > 0 {
            format!("{} · {}", glib::format_size(item.size), item.reason)
        } else {
            item.reason.clone()
        };
        let row = adw::ActionRow::builder()
            .title(item.title())
            .subtitle(subtitle)
            .use_markup(false)
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        list.append(&row);
        checks.push(check);
    }
    // "Clean Up" only when something is checked.
    let checks = Rc::new(checks);
    let update = {
        let dialog = dialog.clone();
        let checks = checks.clone();
        move || dialog.set_response_enabled("clean", checks.iter().any(|c| c.is_active()))
    };
    update();
    for check in checks.iter() {
        let update = update.clone();
        check.connect_toggled(move |_| update());
    }

    dialog.set_extra_child(Some(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(300)
            .child(&list)
            .build(),
    ));

    if dialog.choose_future(Some(&ui.window)).await != "clean" {
        return;
    }
    let chosen: Vec<leftovers::Leftover> = items
        .iter()
        .zip(checks.iter())
        .filter(|(_, check)| check.is_active())
        .map(|(item, _)| item.clone())
        .collect();

    let progress = adw::AlertDialog::builder()
        .heading("Cleaning Up…")
        .extra_child(&adw::Spinner::builder().height_request(32).build())
        .can_close(false)
        .build();
    if chosen.iter().any(|i| matches!(i.kind, leftovers::Kind::AptPurge(_))) {
        progress.set_body("Enter your password if asked.");
    }
    progress.present(Some(&ui.window));
    let count = chosen.len();
    let result = gio::spawn_blocking(move || leftovers::clean(&chosen))
        .await
        .unwrap_or_else(|_| Err(vec!["The cleanup crashed.".into()]));
    progress.force_close();

    match result {
        Ok(()) => ui.toasts.add_toast(adw::Toast::new(&format!(
            "Cleaned up {count} item{}",
            if count == 1 { "" } else { "s" }
        ))),
        Err(errors) => {
            show_error(ui, "Some Items Weren't Cleaned Up", &errors.join("\n")).await;
        }
    }
}

async fn show_error(ui: &Ui, heading: &str, body: &str) {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .default_response("close")
        .close_response("close")
        .build();
    dialog.add_response("close", "Close");
    dialog.choose_future(Some(&ui.window)).await;
}
