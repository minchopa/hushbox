use super::{
    mail_time, status_text, Fresh, CLOSE_GMAIL, COLUMN, DARK, LIGHT, NEW, OPEN_GMAIL, REFRESH, REFRESHING, SETTINGS,
    TITLE, TONE_COLORS,
};
use crate::ipc_client::IpcClient;
use gtk::gdk::ModifierType;
use gtk::glib::{self, Propagation};
use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use hushbox_core::inbox::{empty_text, initial, tone, InboxMail, InboxState, LocalTime};
use hushbox_core::ipc::IpcMessage;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The window's app id on Wayland. It is the name of the desktop file, so the
/// dock shows the window under the Hushbox icon.
const APP_ID: &str = "hushbox";

/// Space beside the column in a narrow window.
const SIDE: i32 = 16;

const CSS: &str = "
.hushbox, .hushbox scrolledwindow, .hushbox viewport, .hushbox .ground, .hushbox list { background: @hbx_ground; color: @hbx_ink; }
.hushbox headerbar { background: @hbx_ground; border: none; box-shadow: none; min-height: 38px; padding: 0 8px; }
.hushbox headerbar .title { color: @hbx_dim; font-size: 90%; font-weight: 400; }
.hushbox .head { padding: 4px 0 14px; }
.hushbox .heading { font-size: 145%; font-weight: 700; }
.hushbox .dim { color: @hbx_dim; font-size: 90%; }
.hushbox .flat-button {
  background: @hbx_control; color: @hbx_ink; border: 1px solid transparent; border-radius: 6px;
  box-shadow: none; text-shadow: none; -gtk-icon-shadow: none; min-height: 24px; padding: 4px 12px;
}
.hushbox .flat-button.icon { min-width: 24px; padding: 4px; }
.hushbox .flat-button:hover { background: @hbx_line; }
.hushbox .flat-button.main { background: @hbx_fill; color: @hbx_on_fill; font-weight: 600; }
.hushbox .flat-button.main:hover { background: shade(@hbx_fill, 1.1); }
.hushbox .flat-button:focus { border-color: @hbx_mark; outline: none; }
.hushbox list row {
  background: @hbx_panel; color: @hbx_ink; border: 1px solid @hbx_line; border-radius: 8px;
  padding: 11px 14px; outline: none;
}
.hushbox list row:hover, .hushbox list row:selected:hover { background: @hbx_hover; }
.hushbox list row.fresh { background: @hbx_tint; }
.hushbox list row:focus { border-color: @hbx_mark; }
.hushbox .sender { font-weight: 700; }
.hushbox .dot { background: @hbx_mark; border-radius: 4px; min-width: 8px; min-height: 8px; }
.hushbox .badge {
  background: @hbx_fill; color: @hbx_on_fill; border-radius: 4px; padding: 1px 6px; font-size: 80%; font-weight: 600;
}
.hushbox .avatar { color: #ffffff; border-radius: 19px; min-width: 38px; min-height: 38px; font-weight: 700; }
.hushbox .mark { background: @hbx_tint; color: @hbx_mark; border-radius: 28px; min-width: 56px; min-height: 56px; font-size: 160%; }
.hushbox .empty-title { font-size: 125%; font-weight: 700; }
";

/// The rules above with the colours that fit the theme. WebKit, which draws the
/// settings, tells a dark theme by the same two signs.
fn css() -> String {
    let dark = gtk::Settings::default().is_some_and(|s| {
        s.is_gtk_application_prefer_dark_theme()
            || s.gtk_theme_name().is_some_and(|name| name.to_ascii_lowercase().ends_with("-dark"))
    });
    let look = if dark { DARK } else { LIGHT };
    let mut css: String = [
        ("ground", look.ground),
        ("panel", look.panel),
        ("hover", look.hover),
        ("line", look.line),
        ("control", look.control),
        ("ink", look.ink),
        ("dim", look.dim),
        ("mark", look.mark),
        ("fill", look.fill),
        ("on_fill", look.on_fill),
        ("tint", look.tint),
    ]
    .iter()
    .map(|(name, color)| format!("@define-color hbx_{name} #{color:06x};\n"))
    .collect();
    css += CSS;
    for (number, color) in TONE_COLORS.iter().enumerate() {
        css += &format!(".hushbox .tone{number} {{ background: #{color:06x}; }}\n");
    }
    css
}

/// A high-contrast theme keeps its own colours.
fn style(provider: &gtk::CssProvider) {
    let theme = gtk::Settings::default().and_then(|s| s.gtk_theme_name()).unwrap_or_default();
    let css = if theme.to_ascii_lowercase().contains("contrast") { String::new() } else { css() };
    if let Err(e) = provider.load_from_data(css.as_bytes()) {
        eprintln!("[inbox] css: {e}");
    }
}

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
    empty_mark: gtk::Label,
    scroll: gtk::ScrolledWindow,
    /// What the daemon sent last.
    state: RefCell<Option<InboxState>>,
    fresh: RefCell<Fresh>,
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
    style(&css);
    if let Some(settings) = gtk::Settings::default() {
        let again = css.clone();
        settings.connect_gtk_theme_name_notify(move |_| style(&again));
        let again = css.clone();
        settings.connect_gtk_application_prefer_dark_theme_notify(move |_| style(&again));
    }
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(&screen, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    let ui = Rc::new(build(&client));
    ui.window.show_all();
    ui.close_gmail.hide();
    ui.empty.hide();
    ui.window.set_focus(None::<&gtk::Widget>);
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
    button.set_valign(gtk::Align::Center);
    button.style_context().add_class("flat-button");
    button.style_context().add_class("icon");
    button.set_tooltip_text(Some(name));
    if let Some(access) = button.accessible() {
        access.set_name(name);
    }
    button
}

fn text_button(text: &str, main: bool) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.set_valign(gtk::Align::Center);
    button.style_context().add_class("flat-button");
    if main {
        button.style_context().add_class("main");
    }
    button
}

fn build(client: &Arc<IpcClient>) -> Ui {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(500, 700);
    window.style_context().add_class("hushbox");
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
    let open_gmail = text_button(OPEN_GMAIL, true);
    let close_gmail = text_button(CLOSE_GMAIL, false);
    sends(&settings, IpcMessage::SettingsRequest);
    sends(&open_gmail, IpcMessage::InboxOpenGmail);
    sends(&close_gmail, IpcMessage::InboxCloseGmail);
    window.set_titlebar(Some(&header));

    let heading = label(TITLE, "heading");
    let status = label("", "dim");
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
    texts.add(&heading);
    texts.add(&status);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    head.style_context().add_class("head");
    head.pack_start(&texts, true, true, 0);
    for button in [&refresh, &settings, &close_gmail, &open_gmail] {
        head.pack_start(button, false, false, 0);
    }
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    // It paints the ground beside the column: a viewport leaves that black on
    // some desktops.
    let ground = gtk::Box::new(gtk::Orientation::Vertical, 0);
    ground.style_context().add_class("ground");
    ground.add(&list);
    scroll.add(&ground);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.pack_start(&head, false, false, 0);
    content.pack_start(&scroll, true, true, 0);
    // A wide window keeps the mails in a column in its middle. The margins
    // change after the layout that asked for them, never inside it.
    let column = [head.clone().upcast::<gtk::Widget>(), list.clone().upcast()];
    content.connect_size_allocate(move |_, area| {
        let side = ((area.width() - COLUMN) / 2).max(SIDE);
        if column[0].margin_start() != side {
            let column = column.clone();
            glib::idle_add_local_once(move || {
                for part in &column {
                    part.set_margin_start(side);
                    part.set_margin_end(side);
                }
            });
        }
    });
    let centered = |class| {
        let label = gtk::Label::new(None);
        label.set_line_wrap(true);
        label.set_justify(gtk::Justification::Center);
        label.style_context().add_class(class);
        label
    };
    let (empty_title, empty_help) = (centered("empty-title"), centered("dim"));
    let empty_open = text_button(OPEN_GMAIL, true);
    empty_open.set_halign(gtk::Align::Center);
    sends(&empty_open, IpcMessage::InboxOpenGmail);
    let empty = gtk::Box::new(gtk::Orientation::Vertical, 12);
    empty.set_border_width(24);
    empty.set_valign(gtk::Align::Center);
    let empty_mark = centered("mark");
    empty_mark.set_halign(gtk::Align::Center);
    empty.add(&empty_mark);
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
    // The user has seen what was new.
    window.connect_focus_out_event(|_, _| {
        on_ui(|ui| {
            if !std::mem::take(&mut *ui.fresh.borrow_mut()).0.is_empty() {
                ui.shown.borrow_mut().1 = None;
                ui.render();
            }
        });
        Propagation::Proceed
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
    Ui {
        window,
        status,
        list,
        close_gmail,
        empty,
        empty_title,
        empty_help,
        empty_mark,
        scroll,
        state: RefCell::default(),
        fresh: RefCell::default(),
        shown: RefCell::default(),
    }
}

fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(EllipsizeMode::End);
    label.style_context().add_class(class);
    label
}

fn row(mail: &InboxMail, with_account: bool, fresh: bool) -> gtk::ListBoxRow {
    let avatar = gtk::Label::new(Some(&initial(&mail.sender)));
    avatar.set_valign(gtk::Align::Center);
    avatar.style_context().add_class("avatar");
    avatar.style_context().add_class(&format!("tone{}", tone(&mail.sender)));

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.set_valign(gtk::Align::Center);
    dot.style_context().add_class("dot");
    top.pack_start(&dot, false, false, 0);
    top.pack_start(&label(&mail.sender, "sender"), true, true, 0);
    if fresh {
        let badge = label(NEW, "badge");
        badge.set_valign(gtk::Align::Center);
        badge.set_ellipsize(EllipsizeMode::None);
        top.pack_start(&badge, false, false, 0);
    }
    let time = label(&mail_time(mail.time), "dim");
    time.set_ellipsize(EllipsizeMode::None);
    top.pack_start(&time, false, false, 0);

    let last = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    last.pack_start(&label(&mail.snippet, "dim"), true, true, 0);
    if with_account {
        let account = label(&mail.account, "dim");
        account.set_max_width_chars(24);
        // Room for the text of the mail in a narrow window.
        account.set_width_chars((mail.account.chars().count() as i32).min(14));
        last.pack_start(&account, false, false, 0);
    }
    let lines = gtk::Box::new(gtk::Orientation::Vertical, 3);
    lines.pack_start(&top, false, false, 0);
    lines.pack_start(&label(&mail.subject, "subject"), false, false, 0);
    lines.pack_start(&last, false, false, 0);

    let content = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    content.pack_start(&avatar, false, false, 0);
    content.pack_start(&lines, true, true, 0);
    let row = gtk::ListBoxRow::new();
    row.set_margin_bottom(6);
    if fresh {
        row.style_context().add_class("fresh");
    }
    row.add(&content);
    row
}

impl Ui {
    fn update(&self, state: InboxState) {
        self.fresh.borrow_mut().update(self.state.borrow().as_ref(), &state);
        *self.state.borrow_mut() = Some(state);
        self.render();
    }

    fn render(&self) {
        let state = self.state.borrow();
        let Some(state) = state.as_ref() else {
            return;
        };
        self.status.set_text(&status_text(state));
        self.close_gmail.set_visible(state.gmail_open);
        let empty = empty_text(state);
        if let Some((title, help)) = empty {
            self.empty_mark.set_text(super::empty_mark(state));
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
        let fresh = self.fresh.borrow();
        for mail in &state.mails {
            let row = row(mail, state.accounts > 1, fresh.has(mail));
            self.list.add(&row);
            if selected.as_ref().is_some_and(|(account, id)| *account == mail.account && *id == mail.id) {
                self.list.select_row(Some(&row));
                if had_focus {
                    row.grab_focus();
                }
            }
        }
        self.list.show_all();
        *shown = (state.mails.clone(), today);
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
