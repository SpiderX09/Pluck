mod appimage;
mod command;
mod history;
mod leftovers;
mod remove;
mod scan;
mod settings;
#[cfg(test)]
mod system_tests;
mod trash;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use scan::{AppEntry, Source};

const APP_ID: &str = "io.github.SpiderX09.Pluck";
const APP_NAME: &str = "Pluck";

/// A running spinner. GTK's own, because adw::Spinner needs libadwaita 1.6 and
/// Ubuntu 24.04 LTS has 1.5.
fn spinner(size: i32) -> gtk::Spinner {
    gtk::Spinner::builder()
        .spinning(true)
        .width_request(size)
        .height_request(size)
        .halign(gtk::Align::Center)
        .build()
}

/// A dialog that shows what is happening while a worker thread works.
struct Progress {
    dialog: adw::AlertDialog,
    status: Arc<Mutex<String>>,
    done: Rc<Cell<bool>>,
}

impl Progress {
    /// Shows `body` until the work has something to say.
    fn show(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) -> Self {
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .extra_child(&spinner(32))
            .can_close(false)
            .build();
        dialog.present(Some(parent));
        let progress =
            Progress { dialog, status: Arc::default(), done: Rc::new(Cell::new(false)) };

        // The worker can't touch widgets, so look at what it said a few times a second.
        let started = std::time::Instant::now();
        let (dialog, status, done) =
            (progress.dialog.downgrade(), progress.status.clone(), progress.done.clone());
        let body = body.to_string();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            let Some(dialog) = dialog.upgrade().filter(|_| !done.get()) else {
                return glib::ControlFlow::Break;
            };
            let said = status.lock().map(|s| s.clone()).unwrap_or_default();
            let mut text = if said.is_empty() { body.clone() } else { format!("{said}…") };
            if started.elapsed() > Duration::from_secs(60) {
                text.push_str(
                    "\n\nThis is taking a while, but it's still working. Don't turn off the \
                     computer.",
                );
            }
            if dialog.body() != text {
                dialog.set_body(&text);
            }
            glib::ControlFlow::Continue
        });
        progress
    }

    /// For the worker: what is happening now.
    fn say(&self) -> impl Fn(&str) + Send + 'static {
        let status = self.status.clone();
        move |text| {
            if let Ok(mut status) = status.lock() {
                *status = text.to_string();
            }
        }
    }

    fn close(self) {
        self.done.set(true);
        self.dialog.force_close();
    }
}

fn main() -> glib::ExitCode {
    // `--version`: what a bug report needs, in one line each.
    if std::env::args().any(|a| a == "--version") {
        let system = std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_string())
            })
            .unwrap_or_else(|| "unknown system".into());
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        println!("System: {system}");
        // Straight from the libraries: the safe wrappers want a display first, and this
        // should work in a terminal without one.
        // SAFETY: these C functions only return constants compiled into the library.
        let (adw_version, gtk_version) = unsafe {
            (
                (
                    adw::ffi::adw_get_major_version(),
                    adw::ffi::adw_get_minor_version(),
                    adw::ffi::adw_get_micro_version(),
                ),
                (
                    gtk::ffi::gtk_get_major_version(),
                    gtk::ffi::gtk_get_minor_version(),
                    gtk::ffi::gtk_get_micro_version(),
                ),
            )
        };
        println!(
            "GTK {}.{}.{}, libadwaita {}.{}.{}",
            gtk_version.0, gtk_version.1, gtk_version.2, adw_version.0, adw_version.1, adw_version.2,
        );
        return glib::ExitCode::SUCCESS;
    }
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
    scrolled: gtk::ScrolledWindow,
    stack: gtk::Stack,
    toasts: adw::ToastOverlay,
    search_entry: gtk::SearchEntry,
    /// Lowercased "name package source" per row, in list order, for search.
    haystacks: RefCell<Vec<String>>,
    /// The last scan, so the list can be re-sorted without scanning again.
    apps: RefCell<Vec<AppEntry>>,
    sort_by_size: Cell<bool>,
    /// Selection mode, for removing several apps at once.
    select_button: gtk::ToggleButton,
    selected: RefCell<HashSet<String>>,
    action_bar: gtk::ActionBar,
    selected_label: gtk::Label,
    batch_button: gtk::Button,
    /// Says when launchers appear or disappear. It only does so while something holds it.
    monitor: gio::AppInfoMonitor,
    /// Counts those changes, so only the last of a series starts a scan.
    rescan: Cell<u32>,
}

/// What a keyboard shortcut does.
type Handler = Box<dyn Fn(&Rc<Ui>)>;

/// Identifies an app across rescans.
fn app_key(app: &AppEntry) -> String {
    format!(
        "{}|{}|{:?}",
        app.source.label(),
        app.package.as_deref().unwrap_or(""),
        app.desktop_file
    )
}


fn build_window(app: &adw::Application) {
    let title = adw::WindowTitle::new(APP_NAME, "Scanning…");
    let search_button = gtk::ToggleButton::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Search")
        .build();
    name_for_screen_readers(&search_button, "Search");
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    let main_menu = gio::Menu::new();
    main_menu.append(Some("Refresh"), Some("win.refresh"));
    main_menu.append(Some("Keyboard Shortcuts"), Some("win.show-help-overlay"));
    main_menu.append(Some("About Pluck"), Some("win.about"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Main Menu")
        .primary(true)
        .menu_model(&main_menu)
        .build();
    name_for_screen_readers(&menu_button, "Main Menu");
    header.pack_end(&menu_button);
    header.pack_end(&search_button);
    let select_button = gtk::ToggleButton::builder()
        .icon_name("selection-mode-symbolic")
        .tooltip_text("Select several apps")
        .build();
    name_for_screen_readers(&select_button, "Select several apps");
    header.pack_end(&select_button);
    let sort_menu = gio::Menu::new();
    sort_menu.append(Some("Sort by Name"), Some("win.sort::name"));
    sort_menu.append(Some("Sort by Size"), Some("win.sort::size"));
    let sort_button = gtk::MenuButton::builder()
        .icon_name("view-sort-descending-symbolic")
        .tooltip_text("Sort")
        .menu_model(&sort_menu)
        .build();
    name_for_screen_readers(&sort_button, "Sort");
    header.pack_end(&sort_button);
    let leftovers_button = gtk::Button::builder()
        .icon_name("edit-clear-all-symbolic")
        .tooltip_text("Find leftovers of removed apps")
        .build();
    name_for_screen_readers(&leftovers_button, "Find leftovers of removed apps");
    header.pack_start(&leftovers_button);
    let history_button = gtk::Button::builder()
        .icon_name("document-open-recent-symbolic")
        .tooltip_text("History")
        .build();
    name_for_screen_readers(&history_button, "History");
    header.pack_start(&history_button);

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
    name_for_screen_readers(&list, "Installed apps");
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
        .child(&spinner(48))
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

    let selected_label = gtk::Label::new(Some("No apps selected"));
    let batch_button = gtk::Button::builder()
        .label("Uninstall…")
        .css_classes(["destructive-action"])
        .sensitive(false)
        .build();
    let action_bar = gtk::ActionBar::builder().revealed(false).build();
    action_bar.pack_start(&selected_label);
    action_bar.pack_end(&batch_button);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&search_bar);
    toolbar.add_bottom_bar(&action_bar);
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
        scrolled,
        stack,
        toasts,
        search_entry,
        haystacks: RefCell::new(Vec::new()),
        apps: RefCell::new(Vec::new()),
        sort_by_size: Cell::new(settings::sort_by_size()),
        select_button,
        selected: RefCell::new(HashSet::new()),
        action_bar,
        selected_label,
        batch_button,
        monitor: gio::AppInfoMonitor::get(),
        rescan: Cell::new(0),
    });

    ui.select_button.connect_toggled({
        let ui = Rc::downgrade(&ui);
        move |button| {
            let Some(ui) = ui.upgrade() else { return };
            ui.selected.borrow_mut().clear();
            ui.action_bar.set_revealed(button.is_active());
            update_selection(&ui);
            render(&ui);
        }
    });
    ui.batch_button.connect_clicked({
        let ui = Rc::downgrade(&ui);
        move |_| {
            let Some(ui) = ui.upgrade() else { return };
            let selected = ui.selected.borrow().clone();
            let apps: Vec<AppEntry> = ui
                .apps
                .borrow()
                .iter()
                .filter(|a| selected.contains(&app_key(a)))
                .cloned()
                .collect();
            match apps.len() {
                0 => {}
                1 => start_uninstall(&ui, apps[0].clone()),
                _ => start_batch_uninstall(&ui, apps),
            }
        }
    });

    let sort = gio::SimpleAction::new_stateful(
        "sort",
        Some(glib::VariantTy::STRING),
        &(if settings::sort_by_size() { "size" } else { "name" }).to_variant(),
    );
    sort.connect_activate({
        let ui = Rc::downgrade(&ui);
        move |action, value| {
            let (Some(ui), Some(value)) = (ui.upgrade(), value) else { return };
            action.set_state(value);
            ui.sort_by_size.set(value.str() == Some("size"));
            settings::set_sort_by_size(ui.sort_by_size.get());
            render(&ui);
        }
    });
    ui.window.add_action(&sort);

    let about = gio::SimpleAction::new("about", None);
    about.connect_activate({
        let window = ui.window.downgrade();
        move |_, _| {
            if let Some(window) = window.upgrade() {
                show_about(&window);
            }
        }
    });
    ui.window.add_action(&about);
    add_screenshot_key(&ui.window);

    // Something was installed or removed, maybe outside Pluck. Package managers change many
    // files in a row, so wait until it's quiet.
    ui.monitor.connect_changed({
        let ui = Rc::downgrade(&ui);
        move |_| {
            let Some(strong) = ui.upgrade() else { return };
            let this = strong.rescan.get().wrapping_add(1);
            strong.rescan.set(this);
            let ui = ui.clone();
            glib::timeout_add_local_once(Duration::from_secs(2), move || {
                if let Some(ui) = ui.upgrade().filter(|ui| ui.rescan.get() == this) {
                    load_apps(&ui);
                }
            });
        }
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

    history_button.connect_clicked({
        let ui = ui.clone();
        move |_| show_history(&ui)
    });

    let on_key = |name: &str, keys: &[&str], run: Handler| {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(&ui);
        action.connect_activate(move |_, _| {
            // Not under an open dialog.
            if let Some(ui) = weak.upgrade().filter(|ui| ui.window.visible_dialog().is_none()) {
                run(&ui);
            }
        });
        ui.window.add_action(&action);
        app.set_accels_for_action(&format!("win.{name}"), keys);
    };
    on_key("refresh", &["F5", "<Control>r"], Box::new(load_apps));
    on_key("search", &["<Control>f"], {
        let search_bar = search_bar.clone();
        Box::new(move |ui| {
            search_bar.set_search_mode(true);
            ui.search_entry.grab_focus();
        })
    });
    on_key("select", &["<Control>s"], {
        Box::new(|ui| ui.select_button.set_active(!ui.select_button.is_active()))
    });
    on_key("history", &["<Control>h"], Box::new(show_history));
    on_key("leftovers", &["<Control>l"], {
        let button = leftovers_button.clone();
        Box::new(move |_| button.emit_clicked())
    });
    on_key("quit", &["<Control>q", "<Control>w"], Box::new(|ui| ui.window.close()));
    add_shortcuts_window(app, &ui.window);

    // Escape leaves selection mode, unless there is something else to close first. In the
    // capture phase, because the window uses Escape itself later.
    let escape = gtk::EventControllerKey::new();
    escape.set_propagation_phase(gtk::PropagationPhase::Capture);
    escape.connect_key_pressed({
        let ui = Rc::downgrade(&ui);
        let search_bar = search_bar.clone();
        move |_, key, _, _| match ui.upgrade() {
            Some(ui)
                if key == gtk::gdk::Key::Escape
                    && ui.select_button.is_active()
                    && !search_bar.is_search_mode()
                    && ui.window.visible_dialog().is_none()
                    && gtk::prelude::GtkWindowExt::focus(&ui.window)
                        .is_none_or(|w| w.ancestor(gtk::Popover::static_type()).is_none()) =>
            {
                ui.select_button.set_active(false);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    ui.window.add_controller(escape);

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

/// Buttons with only an icon need a name a screen reader can say; a tooltip isn't one.
fn name_for_screen_readers(widget: &impl IsA<gtk::Accessible>, name: &str) {
    // GTK may already link a label to it, such as a row's title, and that would win.
    widget.reset_relation(gtk::AccessibleRelation::LabelledBy);
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
}

/// Every shortcut, for the shortcuts window: (group, [(what it does, keys)]).
const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "Apps",
        &[
            ("Search", "<Control>f"),
            ("Show details of the app in focus", "Return"),
            ("Uninstall the app in focus", "Delete"),
            ("Select several apps", "<Control>s"),
            ("Refresh the list", "F5"),
        ],
    ),
    (
        "Pluck",
        &[
            ("Find leftovers", "<Control>l"),
            ("History", "<Control>h"),
            ("Main menu", "F10"),
            ("Keyboard shortcuts", "<Control>question"),
            ("Quit", "<Control>q"),
        ],
    ),
];

fn add_shortcuts_window(app: &adw::Application, window: &adw::ApplicationWindow) {
    let mut groups = String::new();
    for (title, shortcuts) in SHORTCUTS {
        groups.push_str(&format!(
            "<child><object class='GtkShortcutsGroup'><property name='title'>{title}</property>"
        ));
        for (what, keys) in *shortcuts {
            groups.push_str(&format!(
                "<child><object class='GtkShortcutsShortcut'><property name='title'>{what}</property>\
                 <property name='accelerator'>{}</property></object></child>",
                glib::markup_escape_text(keys)
            ));
        }
        groups.push_str("</object></child>");
    }
    let builder = gtk::Builder::from_string(&format!(
        "<interface><object class='GtkShortcutsWindow' id='shortcuts'>\
         <property name='modal'>1</property><child><object class='GtkShortcutsSection'>\
         <property name='section-name'>shortcuts</property>{groups}</object></child>\
         </object></interface>"
    ));
    if let Some(shortcuts) = builder.object::<gtk::ShortcutsWindow>("shortcuts") {
        // This also adds the win.show-help-overlay action.
        window.set_help_overlay(Some(&shortcuts));
        app.set_accels_for_action("win.show-help-overlay", &["<Control>question"]);
    }
}

/// Scans on a worker thread so the window never freezes, then fills the list.
fn load_apps(ui: &Rc<Ui>) {
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let apps = gio::spawn_blocking(|| {
            // GLib only watches for changes once this has been read, and after each change
            // only once it has been read again.
            drop(gio::AppInfo::all());
            scan::scan_apps()
        })
            .await
            .unwrap_or_default();
        *ui.apps.borrow_mut() = apps;
        render(&ui);
    });
}

/// Fills the list from the last scan, in the chosen order.
fn render(ui: &Rc<Ui>) {
    let mut apps = ui.apps.borrow().clone();
    if ui.sort_by_size.get() {
        // Biggest first; the scan already sorted by name, and this sort keeps that order
        // for equal sizes.
        apps.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));
    }
    {
        // Filling the list again must not lose the user's place: keep the scroll position,
        // and for the keyboard, the row in focus.
        let scroll = ui.scrolled.vadjustment().value();
        let focused = ui
            .list
            .focus_child()
            .and_downcast::<gtk::ListBoxRow>()
            .map(|row| row.index());
        // Apps that are gone can't stay selected.
        ui.selected.borrow_mut().retain(|key| apps.iter().any(|a| app_key(a) == *key));
        update_selection(ui);

        ui.title.set_subtitle(&match apps.len() {
            1 => "1 app".to_string(),
            n => format!("{n} apps"),
        });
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
            ui.list.append(&make_row(ui, app));
        }
        apply_filter(ui);
        if let Some(index) = focused {
            let last = ui.haystacks.borrow().len() as i32 - 1;
            if let Some(row) = ui.list.row_at_index(index.min(last)) {
                row.grab_focus();
            }
        }
        // After the new rows have their size.
        let scrolled = ui.scrolled.clone();
        glib::timeout_add_local_once(Duration::from_millis(50), move || {
            scrolled.vadjustment().set_value(scroll);
        });
    }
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
    // Installed more than once: say which copy this is.
    let several = !app.also_from.is_empty();
    let mut subtitle = if several { app.place() } else { app.source.label().to_string() };
    if let Some(pkg) = &app.package {
        subtitle.push_str(" · ");
        subtitle.push_str(pkg);
    }
    if app.essential {
        subtitle.push_str(" · system package");
    }
    if several {
        subtitle.push_str(" · installed more than once");
    }

    let row = adw::ActionRow::builder()
        .title(&app.name)
        .subtitle(&subtitle)
        .use_markup(false)
        .build();

    let icon = app_icon(&app);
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
            (true, format!("Uninstall {}", spoken_name(&app)))
        }
        Source::Other => (false, "Unknown source: can't be uninstalled here".to_string()),
    };
    button.set_sensitive(sensitive);
    button.set_tooltip_text(Some(&tooltip));
    name_for_screen_readers(&button, &tooltip);
    // A disabled button shows no tooltip, so put the reason on the row too.
    if !sensitive {
        row.set_tooltip_text(Some(&tooltip));
    }
    if ui.select_button.is_active() {
        // Selection mode: a checkbox instead of the trash button.
        if sensitive {
            let key = app_key(&app);
            let check = gtk::CheckButton::builder()
                .active(ui.selected.borrow().contains(&key))
                .valign(gtk::Align::Center)
                .build();
            check.connect_toggled({
                let ui = ui.clone();
                move |check| {
                    if check.is_active() {
                        ui.selected.borrow_mut().insert(key.clone());
                    } else {
                        ui.selected.borrow_mut().remove(&key);
                    }
                    update_selection(&ui);
                }
            });
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            // After the line above, which links the check to the row's title.
            name_for_screen_readers(&check, &format!("Select {}", spoken_name(&app)));
        }
        return row;
    }
    button.connect_clicked({
        let ui = ui.clone();
        let app = app.clone();
        move |_| start_uninstall(&ui, app.clone())
    });
    row.add_suffix(&button);
    if sensitive {
        let delete = gtk::ShortcutController::new();
        let button = button.clone();
        delete.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Delete|KP_Delete"),
            Some(gtk::CallbackAction::new(move |_, _| {
                button.emit_clicked();
                glib::Propagation::Stop
            })),
        ));
        row.add_controller(delete);
    }
    row.set_activatable(true);
    row.connect_activated({
        let ui = ui.clone();
        move |_| show_details(&ui, &app, sensitive)
    });
    row
}

/// The name, plus the source when another copy has the same name.
fn spoken_name(app: &AppEntry) -> String {
    if app.also_from.is_empty() {
        app.name.clone()
    } else {
        format!("{} ({})", app.name, app.place())
    }
}

/// Everything Pluck knows about one app.
fn show_details(ui: &Rc<Ui>, app: &AppEntry, removable: bool) {
    let dialog = adw::Dialog::builder().title("Details").content_width(440).build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(6)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();

    let header = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let icon = app_icon(app);
    icon.set_pixel_size(64);
    header.append(&icon);
    let text = |label: &str, class: &str| {
        gtk::Label::builder()
            .label(label)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes([class])
            .build()
    };
    header.append(&text(&app.name, "title-2"));
    if let Some(comment) = &app.comment {
        header.append(&text(comment, "dim-label"));
    }
    content.append(&header);

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let add = |title: &str, value: &str| {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(value)
            .subtitle_selectable(true)
            .use_markup(false)
            .css_classes(["property"])
            .build();
        list.append(&row);
        row
    };
    if let Some(version) = &app.version {
        add("Version", version);
    }
    add("Installed from", &app.place());
    if !app.also_from.is_empty() {
        add("Also installed from", &app.also_from.join("\n"));
    }
    if let Some(package) = app.package.as_ref().filter(|_| app.source != Source::AppImage) {
        add(if app.source == Source::Flatpak { "App ID" } else { "Package" }, package);
    }
    if let Some(size) = &app.size {
        add("Size", size);
    }
    if let Some(file) = &app.appimage {
        add("File", &appimage::tilde(file)).add_suffix(&show_in_files_button(ui, file));
    }
    if let Some(file) = &app.desktop_file {
        add("Launcher", &appimage::tilde(file)).add_suffix(&show_in_files_button(ui, file));
    }
    content.append(&list);

    if removable {
        let button = gtk::Button::builder()
            .label("Uninstall…")
            .halign(gtk::Align::Center)
            .css_classes(["destructive-action", "pill"])
            .build();
        button.connect_clicked({
            let (ui, app, dialog) = (ui.clone(), app.clone(), dialog.clone());
            move |_| {
                dialog.close();
                start_uninstall(&ui, app.clone());
            }
        });
        content.append(&button);
    } else {
        let why = if app.essential {
            "Your system needs this package, so it can't be uninstalled."
        } else {
            "Pluck can't tell where this app came from, so it can't uninstall it."
        };
        content.append(&text(why, "dim-label"));
    }

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&content)
            .build(),
    ));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ui.window));
}

fn app_icon(app: &AppEntry) -> gtk::Image {
    let icon = match &app.icon {
        Some(icon) if icon.starts_with('/') => gtk::Image::from_file(icon),
        Some(icon) => gtk::Image::from_icon_name(icon),
        None => gtk::Image::from_icon_name("application-x-executable"),
    };
    // Decoration: the name is right next to it.
    icon.set_accessible_role(gtk::AccessibleRole::Presentation);
    icon
}

fn update_selection(ui: &Ui) {
    let n = ui.selected.borrow().len();
    ui.selected_label.set_label(&match n {
        0 => "No apps selected".to_string(),
        1 => "1 app selected".to_string(),
        n => format!("{n} apps selected"),
    });
    ui.batch_button.set_sensitive(n > 0);
}

/// Preview → confirm → remove → history → cleanup, for several apps.
fn start_batch_uninstall(ui: &Rc<Ui>, apps: Vec<AppEntry>) {
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        ui.list.set_sensitive(false);
        ui.batch_button.set_sensitive(false);
        let plan = gio::spawn_blocking(move || remove::preview_batch(&apps))
            .await
            .unwrap_or_else(|_| Err("The preview crashed.".into()));
        ui.list.set_sensitive(true);
        update_selection(&ui);
        let plan = match plan {
            Ok(plan) => plan,
            Err(msg) => {
                show_error(&ui, "Can't Uninstall These Apps", &msg).await;
                return;
            }
        };
        if !confirm_batch(&ui, &plan).await {
            return;
        }

        let progress = Progress::show(
            &ui.window,
            &format!("Uninstalling {} Apps…", plan.items.len()),
            "Enter your password if asked.",
        );
        let say = progress.say();
        let (plan, outcome, origins) = gio::spawn_blocking(move || {
            let origins: Vec<Option<String>> =
                plan.items.iter().map(|(app, _)| remove::flatpak_origin(app)).collect();
            let outcome = remove::uninstall_batch(&plan, &say);
            (plan, outcome, origins)
        })
        .await
        .unwrap_or_else(|_| {
            (
                remove::BatchPlan { items: Vec::new(), apt_all: Vec::new(), freed_bytes: 0, warnings: Vec::new() },
                remove::BatchOutcome {
                    results: Vec::new(),
                    problems: vec!["The uninstall crashed. The app list shows what is still installed.".into()],
                },
                Vec::new(),
            )
        });
        progress.close();

        let mut removed = Vec::new();
        let mut failed = Vec::new();
        let mut cancelled = Vec::new();
        let mut unsaved = Vec::new();
        let mut unsaved_why = String::new();
        for (app, result) in outcome.results {
            let index = plan.items.iter().position(|(a, _)| app_key(a) == app_key(&app));
            let mut packages =
                index.map(|i| plan.items[i].1.packages.clone()).unwrap_or_default();
            let result = match result {
                Err(remove::Failure::Partly { removed, message }) => {
                    packages = removed;
                    failed.push(format!("{}: {message}", app.name));
                    Ok(())
                }
                other => other,
            };
            match result {
                Ok(()) => {
                    let origin = index.and_then(|i| origins.get(i).cloned().flatten());
                    let entry = history::Entry::new(
                        app.source,
                        &app.name,
                        packages.clone(),
                        app.user_install,
                        origin,
                    );
                    if let Err(e) = history::add(&entry) {
                        unsaved.push(entry.name);
                        unsaved_why = e.to_string();
                    }
                    removed.push((app, packages));
                }
                Err(remove::Failure::Cancelled) => cancelled.push(app.name),
                Err(
                    remove::Failure::Error(msg) | remove::Failure::Partly { message: msg, .. },
                ) => failed.push(format!("{}: {msg}", app.name)),
            }
        }

        ui.select_button.set_active(false);
        load_apps(&ui);
        if !removed.is_empty() {
            let n = removed.len();
            ui.toasts.add_toast(adw::Toast::new(&format!(
                "{n} app{} uninstalled",
                if n == 1 { "" } else { "s" }
            )));
        }
        let partly = !removed.is_empty() && !cancelled.is_empty();
        if !failed.is_empty() || !outcome.problems.is_empty() || partly {
            // Say what happened to every app, not only the ones that failed.
            let mut report = Vec::new();
            if !removed.is_empty() {
                let names: Vec<&str> = removed.iter().map(|(a, _)| a.name.as_str()).collect();
                report.push(format!("Uninstalled: {}", names.join(", ")));
            }
            if !cancelled.is_empty() {
                report.push(format!("Cancelled, still installed: {}", cancelled.join(", ")));
            }
            report.extend(failed);
            report.extend(outcome.problems);
            show_error(&ui, "Some Uninstalls Had Problems", &report.join("\n\n")).await;
        } else if !cancelled.is_empty() {
            ui.toasts.add_toast(adw::Toast::new("Uninstall cancelled"));
        }
        if !unsaved.is_empty() {
            show_unsaved(&ui, &unsaved.join(", "), &unsaved_why).await;
        }
        if removed.is_empty() {
            return;
        }

        let found = gio::spawn_blocking(move || leftovers::after_uninstall_many(&removed))
            .await
            .unwrap_or_default();
        if !found.is_empty() {
            offer_cleanup(
                &ui,
                "Clean Up After These Apps?",
                "The apps you removed left these behind.",
                found,
            )
            .await;
        }
    });
}

/// Shows every app and what goes with it. Returns true if the user chose Uninstall.
async fn confirm_batch(ui: &Ui, plan: &remove::BatchPlan) -> bool {
    let mut body = format!(
        "{} apps will be removed{}.",
        plan.items.len(),
        if plan.freed_bytes > 0 {
            format!(", freeing about {}", glib::format_size(plan.freed_bytes))
        } else {
            String::new()
        }
    );
    let has = |source: Source| plan.items.iter().any(|(a, _)| a.source == source);
    if has(Source::AppImage) {
        body.push_str(" AppImages go to the Trash.");
    }
    if has(Source::Snap) {
        body.push_str(
            " Your personal files are kept, except snaps' data in ~/snap, which Snap saves \
             a copy of first.",
        );
    } else {
        body.push_str(" Your personal files and settings are kept.");
    }
    if has(Source::Apt) && has(Source::Snap) {
        body.push_str(" You'll be asked for your password twice: once for apt, once for snaps.");
    }
    for warning in &plan.warnings {
        body.push_str("\n\n⚠ ");
        body.push_str(warning);
    }

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let mut covered: HashSet<String> = HashSet::new();
    for (app, preview) in &plan.items {
        let what = match app.source {
            Source::AppImage => format!(
                "{} file{} to the Trash",
                preview.packages.len(),
                if preview.packages.len() == 1 { "" } else { "s" }
            ),
            _ => preview.packages.join(", "),
        };
        if app.source == Source::Apt {
            covered.extend(preview.packages.iter().cloned());
        }
        let what = format!("{} · {what}", app.place());
        let row = adw::ActionRow::builder()
            .title(&app.name)
            .subtitle(&what)
            .use_markup(false)
            .build();
        list.append(&row);
    }
    // Removing apt apps together can take packages none of them takes alone: show those.
    let extra: Vec<&String> = plan.apt_all.iter().filter(|p| !covered.contains(*p)).collect();
    if !extra.is_empty() {
        let extra = extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
        let row = adw::ActionRow::builder()
            .title("Also removed by apt")
            .subtitle(&extra)
            .use_markup(false)
            .build();
        list.append(&row);
    }

    let dialog = adw::AlertDialog::builder()
        .heading(format!("Uninstall {} Apps?", plan.items.len()))
        .body(body)
        .extra_child(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .max_content_height(300)
                .child(&list)
                .build(),
        )
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", "Cancel"), ("uninstall", "Uninstall All")]);
    dialog.set_response_appearance("uninstall", adw::ResponseAppearance::Destructive);
    dialog.choose_future(Some(&ui.window)).await == "uninstall"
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

        let progress = Progress::show(
            &ui.window,
            &format!("Uninstalling {}…", app.name),
            "Enter your password if asked.",
        );
        let say = progress.say();

        let (result, origin) = gio::spawn_blocking({
            let app = app.clone();
            let expected = preview.packages.clone();
            move || {
                // Ask before removing: afterwards Flatpak no longer knows where it came from.
                let origin = remove::flatpak_origin(&app);
                (remove::uninstall(&app, &expected, &say), origin)
            }
        })
        .await
        .unwrap_or_else(|_| {
            (Err(remove::Failure::Error("The uninstall crashed.".into())), None)
        });
        progress.close();

        let mut removed = preview.packages.clone();
        let result = match result {
            // Gone, so it belongs in the history, but say what went wrong.
            Err(remove::Failure::Partly { removed: gone, message }) => {
                removed = gone;
                show_error(&ui, &format!("Problems Uninstalling {}", app.name), &message).await;
                Ok(())
            }
            other => other,
        };
        match result {
            Ok(()) => {
                let entry = history::Entry::new(
                    app.source,
                    &app.name,
                    removed.clone(),
                    app.user_install,
                    origin,
                );
                if let Err(e) = history::add(&entry) {
                    show_unsaved(&ui, &app.name, &e.to_string()).await;
                }
                let done = match app.source {
                    Source::AppImage => format!("{} was moved to the Trash", app.name),
                    _ => format!("{} was uninstalled", app.name),
                };
                ui.toasts.add_toast(adw::Toast::new(&done));
                load_apps(&ui);

                let found = gio::spawn_blocking({
                    let app = app.clone();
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
            Err(remove::Failure::Error(msg) | remove::Failure::Partly { message: msg, .. }) => {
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

/// Lists past uninstalls and cleanups, each with a button to get things back.
fn show_history(ui: &Rc<Ui>) {
    let entries = history::load();
    let dialog = adw::Dialog::builder()
        .title("History")
        .content_width(560)
        .content_height(520)
        .build();
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);

    if entries.is_empty() {
        toolbar.set_content(Some(
            &adw::StatusPage::builder()
                .icon_name("document-open-recent-symbolic")
                .title("Nothing Removed Yet")
                .description(
                    "Apps you uninstall and leftovers you clean up are listed here, so you \
                     can get them back.",
                )
                .build(),
        ));
    } else {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .css_classes(["boxed-list"])
            .build();
        for entry in entries {
            let names: Vec<String> = if entry.is_in_trash() {
                entry.packages.iter().map(|p| appimage::tilde(std::path::Path::new(p))).collect()
            } else {
                entry.packages.clone()
            };
            let short = |names: &[String]| match names {
                [a, b, _, _, ..] => format!("{a}, {b} and {} more", names.len() - 2),
                _ => names.join(", "),
            };
            let mut what = Vec::new();
            if entry.source == Source::AppImage {
                what.extend(names.first().cloned());
            } else if !names.is_empty() {
                what.push(short(&names));
            }
            if !entry.gone.is_empty() {
                what.push(format!("Removed for good: {}", short(&entry.gone)));
            }
            let subtitle = format!("{} · {} · {}", entry.label(), what.join(" · "), entry.when());
            let row = adw::ActionRow::builder()
                .title(&entry.name)
                .subtitle(&subtitle)
                .use_markup(false)
                .build();
            // The whole list, when the row shows only part of it.
            let all: Vec<&str> =
                names.iter().chain(&entry.gone).map(String::as_str).collect();
            row.set_tooltip_text(Some(&all.join("\n")));
            list.append(&row);

            let forget = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Remove from the history")
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            name_for_screen_readers(
                &forget,
                &format!("Remove {} from the history", entry.name),
            );
            forget.connect_clicked({
                let (ui, dialog, entry) = (ui.clone(), dialog.clone(), entry.clone());
                move |_| forget_history(&ui, &dialog, Some(entry.clone()))
            });
            // What was removed for good can't come back.
            if entry.packages.is_empty() {
                row.add_suffix(&forget);
                continue;
            }
            let button = gtk::Button::builder()
                .label(if entry.is_in_trash() { "Restore" } else { "Reinstall" })
                .valign(gtk::Align::Center)
                .build();
            name_for_screen_readers(
                &button,
                &format!(
                    "{} {}",
                    if entry.is_in_trash() { "Restore" } else { "Reinstall" },
                    entry.name
                ),
            );
            button.connect_clicked({
                let ui = ui.clone();
                let dialog = dialog.clone();
                move |_| reinstall(&ui, &dialog, entry.clone())
            });
            row.add_suffix(&button);
            row.add_suffix(&forget);
        }
        let clear = gtk::Button::builder().label("Clear…").build();
        clear.connect_clicked({
            let (ui, dialog) = (ui.clone(), dialog.clone());
            move |_| forget_history(&ui, &dialog, None)
        });
        header.pack_start(&clear);
        toolbar.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(
                    &adw::Clamp::builder()
                        .margin_top(12)
                        .margin_bottom(12)
                        .margin_start(12)
                        .margin_end(12)
                        .child(&list)
                        .build(),
                )
                .build(),
        ));
    }
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ui.window));
}

/// Takes one entry, or with None everything, out of the history, after asking. Files stay
/// in the Trash.
fn forget_history(ui: &Rc<Ui>, history_dialog: &adw::Dialog, entry: Option<history::Entry>) {
    let (ui, history_dialog) = (ui.clone(), history_dialog.clone());
    glib::spawn_future_local(async move {
        let question = adw::AlertDialog::builder()
            .heading(match &entry {
                Some(entry) => format!("Remove {} From the History?", entry.name),
                None => "Clear the History?".into(),
            })
            .body(
                "You won't be able to bring it back from here any more. Files in the Trash \
                 stay there, and nothing is uninstalled.",
            )
            .default_response("cancel")
            .close_response("cancel")
            .build();
        question.add_responses(&[
            ("cancel", "Cancel"),
            ("remove", if entry.is_some() { "Remove" } else { "Clear" }),
        ]);
        question.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        if question.choose_future(Some(&history_dialog)).await != "remove" {
            return;
        }
        let done = match &entry {
            Some(entry) => history::remove(entry),
            None => history::clear(),
        };
        history_dialog.force_close();
        if let Err(e) = done {
            show_error(&ui, "Couldn't Change the History", &e.to_string()).await;
        }
        show_history(&ui);
    });
}

fn reinstall(ui: &Rc<Ui>, history_dialog: &adw::Dialog, entry: history::Entry) {
    let ui = ui.clone();
    let history_dialog = history_dialog.clone();
    glib::spawn_future_local(async move {
        let restoring = entry.is_in_trash();
        let progress = Progress::show(
            &history_dialog,
            &format!("{} {}…", if restoring { "Restoring" } else { "Reinstalling" }, entry.name),
            if restoring {
                "Moving files back from the Trash."
            } else {
                "Downloading and installing. Enter your password if asked."
            },
        );
        let say = progress.say();

        let result = gio::spawn_blocking({
            let entry = entry.clone();
            move || remove::reinstall(&entry, &say)
        })
        .await
        .unwrap_or_else(|_| Err(remove::Failure::Error("The reinstall crashed.".into())));
        progress.close();

        match result {
            Ok(()) => {
                // Keep the record of what was removed for good.
                let saved = if entry.gone.is_empty() {
                    history::remove(&entry)
                } else {
                    let left = history::Entry { packages: Vec::new(), ..entry.clone() };
                    history::replace(&entry, &left)
                };
                history_dialog.close();
                if let Err(e) = saved {
                    show_error(
                        &ui,
                        "Couldn't Update the History",
                        &format!("{} is back, but the history still lists it.\n\n{e}", entry.name),
                    )
                    .await;
                }
                let n = entry.packages.len();
                ui.toasts.add_toast(adw::Toast::new(&if entry.cleanup {
                    format!("{n} item{} restored", if n == 1 { "" } else { "s" })
                } else {
                    format!("{} is back", entry.name)
                }));
                load_apps(&ui);
                if entry.source == Source::Snap {
                    show_error(
                        &ui,
                        &format!("{} Was Reinstalled", entry.name),
                        "Its old settings and data aren't back yet. Snap saved a copy when it \
                         was removed: run “snap saved” in a terminal to find it, then \
                         “sudo snap restore” with its set number.",
                    )
                    .await;
                }
            }
            Err(remove::Failure::Cancelled) => {
                ui.toasts.add_toast(adw::Toast::new("Reinstall cancelled"));
            }
            Err(remove::Failure::Error(msg)) => {
                let what = if restoring { "Restore" } else { "Reinstall" };
                show_error(&ui, &format!("Couldn't {what} {}", entry.name), &msg).await;
            }
            Err(remove::Failure::Partly { removed, message }) => {
                // The history entry now holds only the rest.
                history_dialog.close();
                load_apps(&ui);
                let back: Vec<String> = removed
                    .iter()
                    .map(|p| appimage::tilde(std::path::Path::new(p)))
                    .collect();
                show_error(
                    &ui,
                    "Only Partly Restored",
                    &format!("Restored: {}\n\nNot restored:\n{message}", back.join(", ")),
                )
                .await;
            }
        }
    });
}

/// Lets the user pick leftovers to clean up, then cleans the chosen ones.
async fn offer_cleanup(ui: &Ui, heading: &str, intro: &str, items: Vec<leftovers::Leftover>) {
    let mut body = format!(
        "{intro} Checked files and folders will be moved to the Trash, so you can still restore them."
    );
    if items.iter().any(|i| i.is_permanent()) {
        body.push_str(
            " System settings, packages, old versions and runtimes can't go to the Trash: they are removed \
             for good, and most need your password.",
        );
    }
    if items.iter().any(|i| !i.suggested && !i.is_permanent()) {
        body.push_str(
            "\n\nUnchecked items only share the app's name. Check them only if you're sure \
             they belong to it.",
        );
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
        if item.details.is_empty() {
            let row = adw::ActionRow::builder()
                .title(item.title())
                .subtitle(&subtitle)
                .use_markup(false)
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            if let leftovers::Kind::Path(path) = &item.kind {
                row.add_suffix(&show_in_files_button(ui, path));
            }
            list.append(&row);
        } else {
            // Stands for several things: click the row to see each one.
            let row = adw::ExpanderRow::builder()
                .title(item.title())
                .subtitle(&subtitle)
                .use_markup(false)
                .build();
            row.add_prefix(&check);
            for (name, size) in &item.details {
                let detail =
                    adw::ActionRow::builder().title(name).use_markup(false).build();
                if *size > 0 {
                    let size = gtk::Label::new(Some(&glib::format_size(*size)));
                    size.add_css_class("dim-label");
                    detail.add_suffix(&size);
                }
                row.add_row(&detail);
            }
            list.append(&row);
        }
        name_for_screen_readers(&check, &item.title());
        check.update_property(&[gtk::accessible::Property::Description(&subtitle)]);
        checks.push(check);
    }
    // The total follows the checkboxes, and "Clean Up" needs something checked.
    let total = gtk::Label::builder()
        .wrap(true)
        .justify(gtk::Justification::Center)
        .css_classes(["heading"])
        .build();
    let checks = Rc::new(checks);
    let items = Rc::new(items);
    let update = {
        let dialog = dialog.clone();
        let checks = checks.clone();
        let items = items.clone();
        let total = total.clone();
        move || {
            let checked = items.iter().zip(checks.iter()).filter(|(_, c)| c.is_active());
            total.set_label(&leftovers::selection_summary(checked.map(|(item, _)| item)));
            dialog.set_response_enabled("clean", checks.iter().any(|c| c.is_active()));
        }
    };
    update();
    for check in checks.iter() {
        let update = update.clone();
        check.connect_toggled(move |_| update());
    }

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(300)
            .child(&list)
            .build(),
    );
    content.append(&total);
    dialog.set_extra_child(Some(&content));

    if dialog.choose_future(Some(&ui.window)).await != "clean" {
        return;
    }
    let chosen: Vec<leftovers::Leftover> = items
        .iter()
        .zip(checks.iter())
        .filter(|(_, check)| check.is_active())
        .map(|(item, _)| item.clone())
        .collect();

    let needs_password = chosen.iter().any(|i| i.needs_password());
    let progress = Progress::show(
        &ui.window,
        "Cleaning Up…",
        if needs_password { "Enter your password if asked." } else { "" },
    );
    let say = progress.say();
    let count = chosen.len();
    let name = leftovers::cleanup_name(&chosen);
    let done = gio::spawn_blocking(move || leftovers::clean(&chosen, &say))
        .await
        .unwrap_or_else(|_| leftovers::Cleaned {
            errors: vec!["The cleanup crashed. Look in the Trash for what was moved.".into()],
            ..Default::default()
        });
    progress.close();

    if !done.trashed.is_empty() || !done.gone.is_empty() {
        let entry = history::Entry::cleanup(&name, done.trashed, done.gone);
        if let Err(e) = history::add(&entry) {
            show_unsaved(ui, &entry.name, &e.to_string()).await;
        }
    }
    if done.errors.is_empty() {
        ui.toasts.add_toast(adw::Toast::new(&format!(
            "Cleaned up {count} item{}",
            if count == 1 { "" } else { "s" }
        )));
    } else {
        show_error(ui, "Some Items Weren't Cleaned Up", &done.errors.join("\n")).await;
    }
}

/// Opens the file manager with a leftover selected, to look inside before deciding.
fn show_in_files_button(ui: &Ui, path: &std::path::Path) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text("Show in Files")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    name_for_screen_readers(&button, &format!("Show {} in Files", appimage::tilde(path)));
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    let window = ui.window.clone();
    let toasts = ui.toasts.clone();
    button.connect_clicked(move |_| {
        let toasts = toasts.clone();
        launcher.open_containing_folder(Some(&window), gio::Cancellable::NONE, move |result| {
            if let Err(e) = result {
                let text = format!("Couldn't open the file manager: {}", e.message());
                toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
            }
        });
    });
    button
}

/// Something was removed, but the history file couldn't be written.
async fn show_unsaved(ui: &Ui, what: &str, why: &str) {
    show_error(
        ui,
        "Not Saved in the History",
        &format!(
            "The removal worked, but this couldn't be added to the history: {what}. Pluck \
             can't bring it back for you later. Files that went to the Trash are still \
             there.\n\n{why}"
        ),
    )
    .await;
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

fn show_about(window: &adw::ApplicationWindow) {
    adw::AboutDialog::builder()
        .application_name(APP_NAME)
        .application_icon(APP_ID)
        .developer_name("SpiderX09")
        .version(env!("CARGO_PKG_VERSION"))
        .comments("Uninstall apps and clean up what they leave behind.")
        .website("https://github.com/SpiderX09/Pluck")
        .issue_url("https://github.com/SpiderX09/Pluck/issues")
        .copyright("© 2026 SpiderX09")
        .license_type(gtk::License::MitX11)
        .build()
        .present(Some(window));
}

/// For README screenshots only: with PLUCK_SCREENSHOT_DIR set, creating a file named
/// `take` in that folder saves the window, open dialogs included, as a PNG at twice its
/// size. Without that variable it does nothing at all.
fn add_screenshot_key(window: &adw::ApplicationWindow) {
    let Some(dir) = std::env::var_os("PLUCK_SCREENSHOT_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    let count = Cell::new(0u32);
    let window = window.downgrade();
    glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
        let Some(window) = window.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if std::fs::remove_file(dir.join("take")).is_ok() {
            count.set(count.get() + 1);
            let path = dir.join(format!("shot-{}.png", count.get()));
            match save_screenshot(window.upcast_ref(), &path) {
                Ok(()) => eprintln!("screenshot: {}", path.display()),
                Err(e) => eprintln!("screenshot failed: {e}"),
            }
        }
        glib::ControlFlow::Continue
    });
}

fn save_screenshot(widget: &gtk::Widget, path: &std::path::Path) -> Result<(), String> {
    let (width, height) = (widget.width() as f32, widget.height() as f32);
    let snapshot = gtk::Snapshot::new();
    snapshot.scale(2.0, 2.0);
    gtk::WidgetPaintable::new(Some(widget)).snapshot(&snapshot, width as f64, height as f64);
    let node = snapshot.to_node().ok_or("nothing to draw")?;
    let renderer = gtk::gsk::CairoRenderer::new();
    renderer.realize(None::<&gtk::gdk::Surface>).map_err(|e| e.to_string())?;
    let area = gtk::graphene::Rect::new(0.0, 0.0, width * 2.0, height * 2.0);
    let texture = renderer.render_texture(&node, Some(&area));
    renderer.unrealize();
    texture.save_to_png(path).map_err(|e| e.to_string())
}
