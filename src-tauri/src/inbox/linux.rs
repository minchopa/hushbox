use super::{mail_time, status_text, CLOSE_GMAIL, OPEN_GMAIL, REFRESH, REFRESHING, SETTINGS};
use crate::ipc_client::IpcClient;
use gtk::gdk::ModifierType;
use gtk::glib::{self, Propagation};
use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use hushbox_core::inbox::{empty_text, InboxMail, InboxState, LocalTime};
use hushbox_core::ipc::IpcMessage;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The window's app id on Wayland. It is the name of the desktop file, so the
/// dock shows the window under the Hushbox icon.
const APP_ID: &str = "hushbox";

const CSS: &str = "
.mail { padding: 8px 14px; }
.sender, .subject { font-weight: 600; }
.status { padding: 6px 14px; }
.empty { padding: 24px; }
.empty-title { font-size: 120%; font-weight: 600; }
";

pub fn local_time(unix: i64) -> Option<LocalTime> {
    if unix == 0 {
        return None;
    }
    let time = glib::DateTime::from_unix_local(unix).ok()?;
    Some(LocalTime {
        year: time.year(),
        month: time.month() as u32,
        day: time.day_of_month() as u32,
        hour: time.hour() as u32,
        minute: time.minute() as u32,
    })
}

struct Ui {
    window: gtk::Window,
    status: gtk::Label,
    list: gtk::ListBox,
    close_gmail: gtk::Button,
    /// In place of an empty list: a title, one line of help and a button.
    empty: gtk::Box,
    empty_title: gtk::Label,
    empty_help: gtk::Label,
    scroll: gtk::ScrolledWindow,
    /// The rows on screen, in order, and the day their times were made on.
    shown: RefCell<(Vec<InboxMail>, Option<u32>)>,
}

thread_local! {
    /// Set once on the main thread; the reader thread only posts to it.
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn on_ui(act: impl FnOnce(&Ui) + Send + 'static) {
    glib::idle_add_once(move || {
        if let Some(ui) = UI.with(|ui| ui.borrow().clone()) {
            act(&ui);
        }
    });
}

pub fn run(client: Arc<IpcClient>) -> Result<(), String> {
    glib::set_prgname(Some(APP_ID));
    glib::set_application_name("Hushbox");
    gtk::init().map_err(|e| format!("gtk: {e}"))?;
    let css = gtk::CssProvider::new();
    css.load_from_data(CSS.as_bytes()).map_err(|e| format!("css: {e}"))?;
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(&screen, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    let ui = Rc::new(build(&client));
    ui.window.show_all();
    ui.close_gmail.hide();
    ui.empty.hide();
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    client.start_reader(
        |msg| match msg {
            IpcMessage::InboxState { state } => on_ui(move |ui| ui.update(state)),
            IpcMessage::Show { .. } => on_ui(Ui::present),
            IpcMessage::Shutdown { .. } => on_ui(|_| gtk::main_quit()),
            _ => {}
        },
        || on_ui(|_| gtk::main_quit()),
    )?;
    gtk::main();
    Ok(())
}

fn icon_button(icon: &str, name: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
    button.set_tooltip_text(Some(name));
    if let Some(access) = button.accessible() {
        access.set_name(name);
    }
    button
}

fn build(client: &Arc<IpcClient>) -> Ui {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(460, 640);
    window.set_icon_name(Some(APP_ID));
    let sends = |button: &gtk::Button, msg: IpcMessage| {
        let client = client.clone();
        button.connect_clicked(move |_| {
            let _ = client.send(&msg);
        });
    };
    let header = gtk::HeaderBar::new();
    header.set_title(Some("Hushbox"));
    header.set_show_close_button(true);
    let refresh = icon_button("view-refresh-symbolic", REFRESH);
    let settings = icon_button("emblem-system-symbolic", SETTINGS);
    let open_gmail = gtk::Button::with_label(OPEN_GMAIL);
    let close_gmail = gtk::Button::with_label(CLOSE_GMAIL);
    sends(&settings, IpcMessage::SettingsRequest);
    sends(&open_gmail, IpcMessage::InboxOpenGmail);
    sends(&close_gmail, IpcMessage::InboxCloseGmail);
    header.pack_start(&refresh);
    header.pack_start(&settings);
    header.pack_end(&open_gmail);
    header.pack_end(&close_gmail);
    window.set_titlebar(Some(&header));

    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_ellipsize(EllipsizeMode::End);
    status.style_context().add_class("status");
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.add(&list);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.pack_start(&status, false, false, 0);
    content.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
    content.pack_start(&scroll, true, true, 0);
    let centered = |class| {
        let label = gtk::Label::new(None);
        label.set_line_wrap(true);
        label.set_justify(gtk::Justification::Center);
        label.style_context().add_class(class);
        label
    };
    let (empty_title, empty_help) = (centered("empty-title"), centered("dim-label"));
    let empty_open = gtk::Button::with_label(OPEN_GMAIL);
    empty_open.style_context().add_class("suggested-action");
    empty_open.set_halign(gtk::Align::Center);
    sends(&empty_open, IpcMessage::InboxOpenGmail);
    let empty = gtk::Box::new(gtk::Orientation::Vertical, 12);
    empty.style_context().add_class("empty");
    empty.set_valign(gtk::Align::Center);
    empty.add(&empty_title);
    empty.add(&empty_help);
    empty.add(&empty_open);
    content.pack_start(&empty, true, true, 0);
    window.add(&content);

    let (client_refresh, status_refresh) = (client.clone(), status.clone());
    let ask_refresh = Rc::new(move || {
        status_refresh.set_text(REFRESHING);
        let _ = client_refresh.send(&IpcMessage::InboxRefresh);
    });
    let clicked = ask_refresh.clone();
    refresh.connect_clicked(move |_| clicked());
    let client_open = client.clone();
    list.connect_row_activated(move |_, row| {
        let mail = UI.with(|ui| {
            let ui = ui.borrow();
            let shown = ui.as_ref()?.shown.borrow();
            shown.0.get(usize::try_from(row.index()).ok()?).cloned()
        });
        if let Some(mail) = mail {
            let _ = client_open.send(&IpcMessage::InboxOpenMail { account: mail.account, id: mail.id });
        }
    });
    // Gone from the screen, but still in the dock, and back at once.
    window.connect_delete_event(|window, _| {
        window.iconify();
        Propagation::Stop
    });
    let client_keys = client.clone();
    window.connect_key_press_event(move |window, event| {
        let control = event.state().contains(ModifierType::CONTROL_MASK);
        let key = event.keyval().name().map(|k| k.to_ascii_lowercase()).unwrap_or_default();
        match (control, key.as_str()) {
            (true, "w") => window.iconify(),
            (true, "r") | (false, "f5") => ask_refresh(),
            (true, "q") => {
                let _ = client_keys.send(&IpcMessage::QuitRequest);
            }
            _ => return Propagation::Proceed,
        }
        Propagation::Stop
    });
    Ui { window, status, list, close_gmail, empty, empty_title, empty_help, scroll, shown: RefCell::new((Vec::new(), None)) }
}

fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(EllipsizeMode::End);
    label.style_context().add_class(class);
    label
}

fn row(mail: &InboxMail, with_account: bool) -> gtk::ListBoxRow {
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top.pack_start(&label(&mail.sender, "sender"), true, true, 0);
    let time = gtk::Label::new(Some(&mail_time(mail.time)));
    time.style_context().add_class("dim-label");
    top.pack_end(&time, false, false, 0);
    let lines = gtk::Box::new(gtk::Orientation::Vertical, 2);
    lines.style_context().add_class("mail");
    lines.pack_start(&top, false, false, 0);
    lines.pack_start(&label(&mail.subject, "subject"), false, false, 0);
    if !mail.snippet.is_empty() {
        lines.pack_start(&label(&mail.snippet, "dim-label"), false, false, 0);
    }
    if with_account {
        lines.pack_start(&label(&mail.account, "dim-label"), false, false, 0);
    }
    let row = gtk::ListBoxRow::new();
    row.add(&lines);
    row
}

impl Ui {
    fn update(&self, state: InboxState) {
        self.status.set_text(&status_text(&state));
        self.close_gmail.set_visible(state.gmail_open);
        let empty = empty_text(&state);
        if let Some((title, help)) = empty {
            self.empty_title.set_text(title);
            self.empty_help.set_text(help);
        }
        self.empty.set_visible(empty.is_some());
        self.scroll.set_visible(empty.is_none());
        let today = local_time(super::now()).map(|t| t.day);
        let mut shown = self.shown.borrow_mut();
        if shown.0 == state.mails && shown.1 == today {
            return;
        }
        // The same mail stays selected, whatever came in above it.
        let selected = self
            .list
            .selected_row()
            .and_then(|row| shown.0.get(row.index() as usize))
            .map(|mail| (mail.account.clone(), mail.id.clone()));
        let had_focus = self.list.focus_child().is_some();
        self.list.foreach(|row| self.list.remove(row));
        for mail in &state.mails {
            let row = row(mail, state.accounts > 1);
            self.list.add(&row);
            if selected.as_ref().is_some_and(|(account, id)| *account == mail.account && *id == mail.id) {
                self.list.select_row(Some(&row));
                if had_focus {
                    row.grab_focus();
                }
            }
        }
        self.list.show_all();
        *shown = (state.mails, today);
    }

    fn present(&self) {
        self.window.present();
        insist(&self.window);
    }
}

/// A Wayland compositor may refuse to raise or restore a window without a click
/// in the app itself. A window that is shown anew comes up.
pub fn insist(window: &impl IsA<gtk::Window>) {
    let window: gtk::Window = window.clone().upcast();
    glib::timeout_add_local_once(Duration::from_millis(100), move || {
        if window.is_visible() && !window.is_active() {
            window.hide();
            window.deiconify();
            window.show();
            window.present();
        }
    });
}
