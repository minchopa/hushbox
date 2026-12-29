use super::icon::Icon;
use super::model::{account_name, mute_menu, Panes, shortcut, Key, Shortcut};
use super::*;
use crate::ipc_client::IpcClient;
use gtk::gdk::ModifierType;
use gtk::glib::{self, Propagation};
use gtk::pango::{EllipsizeMode, WrapMode};
use gtk::prelude::*;
use gtk::{cairo, Orientation};
use hushbox_core::inbox::{InboxAccount, InboxMail, LocalTime};
use hushbox_core::ipc::IpcMessage;
use hushbox_core::window_state::{self, Place, WindowState};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The window's app id on Wayland. It is the name of the desktop file, so the
/// dock shows the window under the Hushbox icon.
const APP_ID: &str = "hushbox";

/// Sizes in even steps from the font of the desktop, which is about 14 pixels
/// high: 86, 100, 107, 143 and 171 %.
const CSS: &str = "
.hushbox { background: @hbx_side; color: @hbx_ink; }
.hushbox headerbar { background: @hbx_side; border: none; box-shadow: none; min-height: 36px; padding: 0 8px; }
.hushbox headerbar .title { color: @hbx_dim; font-size: 86%; font-weight: 400; }
.hushbox .dim { color: @hbx_dim; }
.hushbox .small { font-size: 86%; }
.hushbox .strong { font-weight: 600; }
.hushbox .line { background: @hbx_line; min-width: 1px; min-height: 1px; }
.hushbox .split { background: transparent; }
.hushbox label selection { background: @hbx_tint; color: @hbx_ink; }

.hushbox .panel { background: @hbx_panel; border: 1px solid @hbx_line; border-radius: 12px; }
.hushbox .panel.narrow { border: none; border-radius: 0; }
.hushbox .ground, .hushbox .ground list { background: @hbx_panel; color: @hbx_ink; }
.hushbox scrolledwindow, .hushbox viewport { background: transparent; border: none; }
.hushbox scrolledwindow undershoot, .hushbox scrolledwindow overshoot, .hushbox scrolledwindow junction { background: none; border: none; box-shadow: none; }
.hushbox scrollbar { background: transparent; border: none; }
.hushbox scrollbar slider {
  background: @hbx_thumb; background-clip: padding-box; border: 3px solid transparent; border-radius: 6px;
  min-width: 4px; min-height: 32px; margin: 0;
}
.hushbox scrollbar slider:hover, .hushbox scrollbar slider:active { background-color: @hbx_thumb_hover; }

.hushbox button, .hushbox list row {
  background: transparent; color: @hbx_ink; border: none; border-radius: 10px; box-shadow: none; text-shadow: none;
  font-weight: 400; outline: 2px solid @hbx_mark; outline-offset: -2px; -gtk-outline-radius: 10px;
}
.hushbox .side list { background: transparent; }
.hushbox .side list row, .hushbox .side button { min-height: 24px; padding: 6px 12px; }
.hushbox .side .icon-area { color: @hbx_dim; }
.hushbox .side list row:hover, .hushbox .side button:hover { background: @hbx_side_hover; }
.hushbox .side list row:selected { background: @hbx_side_here; font-weight: 600; }
.hushbox .side list row:selected .dim, .hushbox .side list row:selected .icon-area { color: @hbx_ink; }

.hushbox .button { background: @hbx_field; min-height: 24px; padding: 4px 14px; }
.hushbox .button:hover { background: @hbx_field_hover; }
.hushbox .button.main { background: @hbx_fill; color: @hbx_on_fill; font-weight: 600; }
.hushbox .button.main:hover { background: @hbx_fill_hover; }
.hushbox .button.bare { background: transparent; min-width: 24px; padding: 4px; }
.hushbox .button.bare:hover { background: @hbx_field_hover; }
.hushbox .button.menu { font-weight: 600; padding: 4px 8px; }
.hushbox entry {
  background: @hbx_field; color: @hbx_ink; border: 2px solid @hbx_field; border-radius: 10px; box-shadow: none;
  min-height: 32px; padding: 0 10px; caret-color: @hbx_ink;
}
.hushbox entry image { color: @hbx_dim; }
.hushbox entry image.left { margin-right: 8px; }
.hushbox entry:focus { border-color: @hbx_mark; }
.hushbox entry selection { background: @hbx_tint; color: @hbx_ink; }

.hushbox .heading { font-size: 143%; font-weight: 600; }
.hushbox .ground list row { padding: 10px 12px; margin-bottom: 2px; }
.hushbox .ground list row:hover { background: @hbx_hover; }
.hushbox .wide .ground list row:selected, .hushbox .ground list row:selected:focus { background: @hbx_chosen; }
.hushbox .new { color: @hbx_mark; }

.hushbox .subject { font-size: 171%; font-weight: 600; }
.hushbox .text { font-size: 107%; }
.hushbox .sign { color: @hbx_dim; }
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
        ("side", look.side),
        ("side_hover", look.side_hover),
        ("side_here", look.side_here),
        ("panel", look.panel),
        ("hover", look.hover),
        ("chosen", look.chosen),
        ("line", look.line),
        ("field", look.field),
        ("field_hover", look.field_hover),
        ("ink", look.ink),
        ("dim", look.dim),
        ("fill", look.fill),
        ("fill_hover", look.fill_hover),
        ("on_fill", look.on_fill),
        ("mark", look.mark),
        ("tint", look.tint),
        ("thumb", look.thumb),
        ("thumb_hover", look.thumb_hover),
    ]
    .iter()
    .map(|(name, color)| format!("@define-color hbx_{name} #{color:06x};\n"))
    .collect();
    css += CSS;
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
    client: Arc<IpcClient>,
    window: gtk::Window,
    model: RefCell<Model>,
    panes: Cell<Panes>,
    /// The program changes a selection itself: no answer to it is needed.
    busy: Cell<bool>,

    side: gtk::Box,
    nav: gtk::ListBox,
    close_gmail: gtk::Button,

    /// In place of the sidebar in a narrow window.
    top: gtk::Box,
    menu_name: gtk::Label,
    top_close: gtk::Button,

    /// The title of the list. A narrow window shows the name in the menu.
    head: gtk::Box,
    top_refresh: gtk::Button,
    search: gtk::Entry,
    panel: gtk::Box,
    list_pane: gtk::Box,
    status: gtk::Label,
    scroll: gtk::ScrolledWindow,
    list: gtk::ListBox,
    empty: gtk::Box,
    empty_sign: gtk::DrawingArea,
    empty_icon: Rc<Cell<Icon>>,
    empty_title: gtk::Label,
    empty_help: gtk::Label,

    preview: gtk::Box,
    /// The line between list and preview; it can be dragged.
    split: gtk::EventBox,
    mail: gtk::Box,
    subject: gtk::Label,
    sender: gtk::Label,
    address: gtk::Label,
    time: gtk::Label,
    account: gtk::Label,
    text: gtk::Label,
    part: gtk::Label,

    /// What the rows on screen were made of, and the day of their times.
    rows: RefCell<(Vec<Row>, Option<u32>)>,
    accounts: RefCell<Vec<InboxAccount>>,
    /// The menu of a mail, kept while it is open.
    menu: RefCell<Option<gtk::Menu>>,

    /// Where size and split are kept, and what they are now.
    layout_file: PathBuf,
    size: Cell<Place>,
    list_width: Cell<Option<i32>>,
    /// Width of everything below the title bar.
    width: Cell<i32>,
    /// While the split is dragged: the pointer minus the width of the list.
    drag: Cell<Option<f64>>,
}

/// A mail, whether it is new, and the account it is marked with.
type Row = (InboxMail, bool, Option<String>);

thread_local! {
    /// Set once on the main thread; the reader thread only posts to it.
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn with_ui(act: impl FnOnce(&Ui)) {
    if let Some(ui) = UI.with(|ui| ui.borrow().clone()) {
        act(&ui);
    }
}

fn on_ui(act: impl FnOnce(&Ui) + Send + 'static) {
    glib::idle_add_once(move || with_ui(act));
}

pub fn run(client: Arc<IpcClient>, layout_file: PathBuf) -> Result<(), String> {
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
    let saved = window_state::load(&layout_file);
    let ui = Rc::new(build(&client, layout_file, &saved));
    UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
    ui.render();
    ui.arrange(Panes::new(ui.size.get().width, saved.inbox_list_width));
    if ui.size.get().maximized {
        ui.window.maximize();
    }
    ui.window.show();
    ui.list.grab_focus();
    client.start_reader(
        |msg| match msg {
            IpcMessage::InboxState { state } => on_ui(move |ui| {
                ui.model.borrow_mut().update(state);
                ui.render();
            }),
            IpcMessage::Show { .. } => on_ui(Ui::present),
            IpcMessage::Shutdown { .. } => on_ui(|_| gtk::main_quit()),
            _ => {}
        },
        || on_ui(|_| gtk::main_quit()),
    )?;
    gtk::main();
    ui.save_layout();
    Ok(())
}

/// Draws the icon in the colour of the text around it.
fn icon_area(icon: Rc<Cell<Icon>>, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_size_request(size, size);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    area.style_context().add_class("icon-area");
    area.connect_draw(move |area, context| {
        let color = area.style_context().color(area.state_flags());
        context.set_source_rgba(color.red(), color.green(), color.blue(), color.alpha());
        let scale = f64::from(size) / f64::from(super::icon::SIZE);
        context.translate(
            f64::from(area.allocated_width() - size) / 2.0,
            f64::from(area.allocated_height() - size) / 2.0,
        );
        context.scale(scale, scale);
        context.set_line_width(f64::from(super::icon::LINE) / scale);
        context.set_line_cap(cairo::LineCap::Round);
        context.set_line_join(cairo::LineJoin::Round);
        for line in icon.get().lines() {
            for (x, y) in line {
                context.line_to(x.into(), y.into());
            }
            let _ = context.stroke();
        }
        Propagation::Proceed
    });
    area
}

fn icon(icon: Icon, size: i32) -> gtk::DrawingArea {
    icon_area(Rc::new(Cell::new(icon)), size)
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(EllipsizeMode::End);
    for class in classes {
        label.style_context().add_class(class);
    }
    label
}

/// A label that is never cut.
fn whole(text: &str, classes: &[&str]) -> gtk::Label {
    let label = label(text, classes);
    label.set_ellipsize(EllipsizeMode::None);
    label.set_valign(gtk::Align::Center);
    label
}

fn row_of(space: i32) -> gtk::Box {
    gtk::Box::new(Orientation::Horizontal, space)
}

fn column_of(space: i32, class: &str) -> gtk::Box {
    let column = gtk::Box::new(Orientation::Vertical, space);
    if !class.is_empty() {
        column.style_context().add_class(class);
    }
    column
}

fn line() -> gtk::Box {
    column_of(0, "line")
}

/// A button with an icon, a text or both. The name is for a screen reader
/// and, without a text, for a tooltip.
fn button(sign: Option<Icon>, text: &str, name: &str, classes: &[&str]) -> gtk::Button {
    let content = row_of(if classes.is_empty() { 10 } else { 8 });
    if let Some(sign) = sign {
        content.add(&icon(sign, if classes.is_empty() || text.is_empty() { 20 } else { 18 }));
    }
    if !text.is_empty() {
        content.add(&whole(text, &[]));
    }
    if !classes.is_empty() {
        content.set_halign(gtk::Align::Center);
    }
    let button = gtk::Button::new();
    button.add(&content);
    for class in classes {
        button.style_context().add_class(class);
    }
    if text != name {
        button.set_tooltip_text(Some(name));
    }
    if let Some(access) = button.accessible() {
        access.set_name(if text.is_empty() { name } else { text });
    }
    button
}

fn on_click(button: &gtk::Button, act: impl Fn(&Ui) + 'static) -> &gtk::Button {
    button.connect_clicked(move |_| with_ui(&act));
    button
}

fn scrolled(content: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.add(content);
    scroll
}

fn send(msg: IpcMessage) -> impl Fn(&Ui) {
    move |ui| ui.send(msg.clone())
}

fn build(client: &Arc<IpcClient>, layout_file: PathBuf, saved: &WindowState) -> Ui {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    // The size only: where a window goes is the desktop's choice here.
    let mut size = Place { width: SIZE.0, height: SIZE.1, ..Place::default() };
    if let Some(place) = saved.inbox {
        size = Place {
            width: place.width.max(MIN_SIZE.0),
            height: place.height.max(MIN_SIZE.1),
            x: None,
            y: None,
            ..place
        };
    }
    window.set_default_size(size.width, size.height);
    window.style_context().add_class("hushbox");
    window.set_icon_name(Some(APP_ID));
    let header = gtk::HeaderBar::new();
    header.set_title(Some("Hushbox"));
    header.set_show_close_button(true);
    window.set_titlebar(Some(&header));

    // The sidebar.
    let nav = gtk::ListBox::new();
    nav.set_selection_mode(gtk::SelectionMode::Browse);
    nav.set_header_func(Some(Box::new(|row, _| {
        let title = (row.index() == 1 && row.header().is_none()).then(|| label(ACCOUNTS, &["dim", "small"]));
        if let Some(title) = title {
            title.set_margin_start(12);
            title.set_margin_top(16);
            title.set_margin_bottom(6);
            title.show();
            row.set_header(Some(&title));
        }
    })));
    nav.connect_row_selected(|_, row| {
        let Some(index) = row.map(|row| row.index()) else { return };
        with_ui(|ui| {
            if !ui.busy.get() {
                let account = ui.accounts.borrow().get((index as usize).wrapping_sub(1)).map(|a| a.email.clone());
                ui.model.borrow_mut().set_account(account);
                ui.render();
            }
        });
    });
    let close_gmail = button(Some(Icon::Close), CLOSE_GMAIL, CLOSE_GMAIL, &[]);
    let open_gmail = button(Some(Icon::External), OPEN_GMAIL, OPEN_GMAIL, &[]);
    let settings = button(Some(Icon::Sliders), SETTINGS, SETTINGS, &[]);
    let side = column_of(2, "side");
    side.set_size_request(Panes::new(SIZE.0, None).sidebar, -1);
    let inner = column_of(0, "");
    inner.set_border_width(12);
    inner.pack_start(&scrolled(&nav), true, true, 0);
    inner.pack_start(on_click(&close_gmail, send(IpcMessage::InboxCloseGmail)), false, false, 0);
    inner.pack_start(on_click(&open_gmail, send(IpcMessage::InboxOpenGmail)), false, false, 0);
    inner.pack_start(on_click(&settings, send(IpcMessage::SettingsRequest)), false, false, 0);
    side.pack_start(&inner, true, true, 0);
    side.show_all();

    // The same in a narrow window.
    let menu_name = whole(ALL, &[]);
    menu_name.set_ellipsize(EllipsizeMode::End);
    let menu = gtk::Button::new();
    let menu_content = row_of(4);
    menu_content.add(&menu_name);
    menu_content.add(&icon(Icon::Down, 16));
    menu.add(&menu_content);
    menu.style_context().add_class("button");
    menu.style_context().add_class("bare");
    menu.style_context().add_class("menu");
    menu.connect_clicked(|menu| with_ui(|ui| ui.account_menu(menu)));
    menu.set_halign(gtk::Align::Start);
    let top_settings = button(Some(Icon::Sliders), "", SETTINGS, &["button", "bare"]);
    let top_close = button(None, CLOSE_GMAIL, CLOSE_GMAIL, &["button"]);
    let top_open = button(None, OPEN_GMAIL, OPEN_GMAIL, &["button", "main"]);
    let top = row_of(8);
    top.set_margin_top(10);
    top.set_margin_start(4);
    top.set_margin_end(12);
    top.pack_start(&menu, true, true, 0);
    top.pack_start(on_click(&top_settings, send(IpcMessage::SettingsRequest)), false, false, 0);
    top.pack_start(on_click(&top_close, send(IpcMessage::InboxCloseGmail)), false, false, 0);
    top.pack_start(on_click(&top_open, send(IpcMessage::InboxOpenGmail)), false, false, 0);
    top.show_all();

    // The search field.
    let search = gtk::Entry::new();
    search.set_placeholder_text(Some(SEARCH));
    search.set_tooltip_text(Some(SEARCH_HELP));
    search.set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some("edit-find-symbolic"));
    search.set_icon_activatable(gtk::EntryIconPosition::Primary, false);
    search.connect_changed(|search| {
        let text = search.text();
        search.set_icon_from_icon_name(
            gtk::EntryIconPosition::Secondary,
            (!text.is_empty()).then_some("edit-clear-symbolic"),
        );
        with_ui(|ui| {
            ui.model.borrow_mut().set_query(&text);
            ui.render();
        });
    });
    search.connect_icon_press(|search, place, _| {
        if place == gtk::EntryIconPosition::Secondary {
            search.set_text("");
        }
    });
    search.connect_activate(|_| with_ui(Ui::focus_list));
    search.set_margin_start(12);
    let refresh = || {
        let button = button(Some(Icon::Refresh), "", REFRESH, &["button", "bare"]);
        button.set_margin_end(12);
        button.set_valign(gtk::Align::Center);
        on_click(&button, Ui::refresh);
        button
    };
    let top_refresh = refresh();
    let toolbar = row_of(0);
    toolbar.set_margin_top(12);
    toolbar.pack_start(&search, true, true, 0);
    toolbar.pack_start(&top_refresh, false, false, 0);

    // The list.
    let head = row_of(8);
    head.set_margin_start(24);
    head.set_margin_top(14);
    head.pack_start(&label(TITLE, &["heading"]), true, true, 0);
    head.pack_start(&refresh(), false, false, 0);
    let status = label("", &["dim", "small"]);
    status.set_margin_start(24);
    status.set_margin_end(12);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Browse);
    list.connect_row_selected(|_, row| {
        let Some(index) = row.map(|row| row.index()) else { return };
        with_ui(|ui| {
            if !ui.busy.get() {
                ui.model.borrow_mut().select(index as usize);
                ui.render_preview();
            }
        });
    });
    list.connect_row_activated(|_, row| {
        let index = row.index() as usize;
        with_ui(|ui| {
            ui.model.borrow_mut().select(index);
            ui.open();
        });
    });
    // The menu of a mail: a right click, or the menu key.
    list.connect_button_press_event(|list, event| {
        let row = list.row_at_y(event.position().1 as i32).filter(|_| event.button() == 3);
        let Some(row) = row else { return Propagation::Proceed };
        with_ui(|ui| ui.mail_menu(&row, Some(event)));
        Propagation::Stop
    });
    list.connect_popup_menu(|list| {
        let Some(row) = list.selected_row() else { return false };
        with_ui(|ui| ui.mail_menu(&row, None));
        true
    });
    // It paints the ground below the last mail: a viewport leaves that black
    // on some desktops.
    let ground = column_of(0, "ground");
    list.set_margin_start(12);
    list.set_margin_end(12);
    ground.add(&list);
    let scroll = scrolled(&ground);
    // The round corners of the panel stay free.
    scroll.set_margin_top(12);
    scroll.set_margin_bottom(12);
    scroll.set_margin_start(1);
    scroll.show_all();
    let centered = |classes: &[&str]| {
        let label = whole("", classes);
        label.set_line_wrap(true);
        label.set_justify(gtk::Justification::Center);
        label.set_xalign(0.5);
        label
    };
    let empty_icon = Rc::new(Cell::new(Icon::Wait));
    let empty_sign = icon_area(empty_icon.clone(), 32);
    let sign = gtk::Box::new(Orientation::Vertical, 0);
    sign.set_halign(gtk::Align::Center);
    sign.style_context().add_class("sign");
    sign.pack_start(&empty_sign, true, true, 0);
    let (empty_title, empty_help) = (centered(&["strong"]), centered(&["dim", "small"]));
    empty_help.set_max_width_chars(30);
    let empty_open = button(None, OPEN_GMAIL, OPEN_GMAIL, &["button", "main"]);
    empty_open.set_halign(gtk::Align::Center);
    let empty = column_of(10, "");
    empty.set_border_width(24);
    empty.set_valign(gtk::Align::Center);
    empty.add(&sign);
    empty.add(&empty_title);
    empty.add(&empty_help);
    empty.add(on_click(&empty_open, send(IpcMessage::InboxOpenGmail)));
    empty.show_all();
    let list_pane = column_of(0, "");
    list_pane.pack_start(&top, false, false, 0);
    list_pane.pack_start(&head, false, false, 0);
    list_pane.pack_start(&status, false, false, 0);
    list_pane.pack_start(&toolbar, false, false, 0);
    list_pane.pack_start(&scroll, true, true, 0);
    list_pane.pack_start(&empty, true, true, 0);

    // The preview.
    let subject = label("", &["subject"]);
    subject.set_line_wrap(true);
    subject.set_line_wrap_mode(WrapMode::WordChar);
    subject.set_lines(3);
    let open_mail = button(Some(Icon::External), OPEN_MAIL, OPEN_MAIL, &["button", "main"]);
    let reply = button(Some(Icon::Reply), REPLY, REPLY_HELP, &["button"]);
    let actions = row_of(8);
    actions.pack_start(on_click(&open_mail, Ui::open), false, false, 0);
    actions.pack_start(on_click(&reply, Ui::reply), false, false, 0);
    let (sender, address) = (label("", &["strong"]), label("", &["dim", "small"]));
    let account = label("", &["dim", "small"]);
    let time = whole("", &["dim", "small"]);
    time.set_valign(gtk::Align::Start);
    let first = row_of(16);
    first.pack_start(&sender, true, true, 0);
    first.pack_start(&time, false, false, 0);
    let from = column_of(3, "");
    for part in [first.upcast_ref::<gtk::Widget>(), address.upcast_ref(), account.upcast_ref()] {
        from.add(part);
    }
    let paragraph = |classes: &[&str]| {
        let label = whole("", classes);
        label.set_line_wrap(true);
        label.set_line_wrap_mode(WrapMode::WordChar);
        label.set_yalign(0.0);
        label
    };
    let (text, part) = (paragraph(&["text"]), paragraph(&["dim", "small"]));
    // Room between the lines, for reading.
    let lines = gtk::pango::AttrList::new();
    lines.insert(pango::AttrFloat::new_line_height(1.15));
    text.set_attributes(Some(&lines));
    text.set_selectable(true);
    // Only the mouse gets there: a selected text would look like a mistake.
    text.set_can_focus(false);
    let mail = column_of(0, "");
    mail.set_margin_start(32);
    mail.set_margin_bottom(20);
    for (part, above) in [
        (actions.upcast_ref::<gtk::Widget>(), 14),
        (subject.upcast_ref(), 24),
        (from.upcast_ref(), 16),
        (line().upcast_ref(), 16),
        (text.upcast_ref(), 20),
        (part.upcast_ref(), 20),
    ] {
        part.set_margin_top(above);
        mail.add(part);
    }
    mail.show_all();
    let ground = column_of(0, "ground");
    ground.add(&mail);
    let preview = column_of(0, "");
    let preview_scroll = scrolled(&ground);
    preview_scroll.show_all();
    preview_scroll.set_margin_bottom(12);
    preview_scroll.set_margin_end(1);
    preview.pack_start(&preview_scroll, true, true, 0);

    let panel = row_of(0);
    panel.style_context().add_class("panel");
    let split = splitter();
    panel.pack_start(&list_pane, false, true, 0);
    panel.pack_start(&split, false, false, 0);
    panel.pack_start(&preview, true, true, 0);
    let root = row_of(0);
    root.pack_start(&side, false, false, 0);
    root.pack_start(&panel, true, true, 0);
    // The panes of a wide window must not keep it wide. The panes change after
    // the layout that asked for it, never inside it.
    let frame = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    frame.set_policy(gtk::PolicyType::External, gtk::PolicyType::External);
    frame.set_size_request(MIN_SIZE.0, MIN_SIZE.1);
    frame.add(&root);
    frame.connect_size_allocate(|_, area| {
        let width = area.width();
        with_ui(|ui| {
            ui.width.set(width);
            let panes = Panes::new(width, ui.list_width.get());
            if ui.panes.get() != panes {
                on_ui(move |ui| ui.arrange(panes));
            }
        });
    });
    window.connect_size_allocate(|window, _| {
        with_ui(|ui| ui.track_size(window));
    });
    window.add(&frame);
    for part in [&toolbar, &head, &panel, &root] {
        part.show_all();
    }
    frame.show();
    if let Some(viewport) = root.parent() {
        viewport.show();
    }
    header.show_all();

    // The user has seen what was new.
    window.connect_focus_out_event(|_, _| {
        on_ui(|ui| {
            ui.save_layout();
            if ui.model.borrow_mut().seen() {
                ui.render();
            }
        });
        Propagation::Proceed
    });
    // Gone from the screen, but still in the dock, and back at once.
    window.connect_delete_event(|window, _| {
        with_ui(Ui::save_layout);
        window.iconify();
        Propagation::Stop
    });
    window.connect_key_press_event(|_, event| {
        let state = event.state();
        let (control, alt) = (state.contains(ModifierType::CONTROL_MASK), state.contains(ModifierType::MOD1_MASK));
        let key = event.keyval().name().map(|k| k.to_ascii_lowercase()).unwrap_or_default();
        let mut used = false;
        if let Some(key) = key_named(&key) {
            with_ui(|ui| used = ui.key(key, control, alt));
        }
        if used { Propagation::Stop } else { Propagation::Proceed }
    });
    Ui {
        client: client.clone(),
        window,
        model: RefCell::default(),
        panes: Cell::new(Panes::new(0, None)),
        busy: Cell::new(false),
        side,
        nav,
        close_gmail,
        top,
        menu_name,
        top_close,
        head,
        top_refresh,
        search,
        panel,
        list_pane,
        status,
        scroll,
        list,
        empty,
        empty_sign,
        empty_icon,
        empty_title,
        empty_help,
        preview,
        split,
        mail,
        subject,
        sender,
        address,
        time,
        account,
        text,
        part,
        rows: RefCell::default(),
        accounts: RefCell::default(),
        menu: RefCell::default(),
        layout_file,
        size: Cell::new(size),
        list_width: Cell::new(saved.inbox_list_width),
        width: Cell::new(size.width),
        drag: Cell::new(None),
    }
}

/// The line between list and preview, with room to take hold of it.
fn splitter() -> gtk::EventBox {
    let split = gtk::EventBox::new();
    split.style_context().add_class("split");
    split.set_size_request(7, -1);
    let rule = line();
    rule.set_halign(gtk::Align::Center);
    split.add(&rule);
    split.add_events(
        gtk::gdk::EventMask::BUTTON_PRESS_MASK
            | gtk::gdk::EventMask::BUTTON_RELEASE_MASK
            | gtk::gdk::EventMask::BUTTON1_MOTION_MASK,
    );
    split.connect_realize(|split| {
        if let Some(window) = split.window() {
            window.set_cursor(gtk::gdk::Cursor::from_name(&window.display(), "col-resize").as_ref());
        }
    });
    split.connect_button_press_event(|_, event| {
        if event.button() == 1 {
            with_ui(|ui| ui.drag.set(Some(event.root().0 - f64::from(ui.list_pane.allocated_width()))));
        }
        Propagation::Stop
    });
    split.connect_motion_notify_event(|_, event| {
        let at = event.root().0;
        with_ui(|ui| {
            if let Some(origin) = ui.drag.get() {
                ui.drag_split((at - origin) as i32);
            }
        });
        Propagation::Stop
    });
    split.connect_button_release_event(|_, _| {
        with_ui(|ui| {
            if ui.drag.take().is_some() {
                ui.save_layout();
            }
        });
        Propagation::Stop
    });
    split.show_all();
    split
}

/// The key with this name, in lower case, if a shortcut may use it.
fn key_named(name: &str) -> Option<Key> {
    Some(match name {
        "escape" => Key::Escape,
        "down" => Key::Down,
        "f5" => Key::F5,
        "slash" | "kp_divide" => Key::Char('/'),
        _ => {
            let name = name.strip_prefix("kp_").unwrap_or(name);
            let mut letters = name.chars();
            let letter = letters.next().filter(char::is_ascii_alphanumeric)?;
            if letters.next().is_some() {
                return None;
            }
            Key::Char(letter)
        }
    })
}

fn nav_row(sign: Icon, name: &str, help: Option<&str>, count: usize) -> gtk::ListBoxRow {
    let content = row_of(10);
    content.pack_start(&icon(sign, 20), false, false, 0);
    let text = label(name, &[]);
    text.set_tooltip_text(help);
    content.pack_start(&text, true, true, 0);
    let row = gtk::ListBoxRow::new();
    if let Some(count) = badge(count) {
        content.pack_start(&whole(&count, &["dim", "small"]), false, false, 0);
    }
    row.add(&content);
    row.show_all();
    row
}

fn mail_row((mail, fresh, tag): &Row) -> gtk::ListBoxRow {
    let first = row_of(8);
    first.pack_start(&label(&mail.sender, &["strong"]), true, true, 0);
    if *fresh {
        first.pack_start(&whole(NEW, &["new", "small"]), false, false, 0);
    }
    if let Some(tag) = tag {
        first.pack_start(&whole(tag, &["dim", "small"]), false, false, 0);
    }
    first.pack_start(&whole(&mail_time(mail.time), &["dim", "small"]), false, false, 0);
    let lines = column_of(2, "");
    lines.add(&first);
    lines.add(&label(&mail.subject, &[]));
    lines.add(&label(&mail.snippet, &["dim", "small"]));
    let row = gtk::ListBoxRow::new();
    row.add(&lines);
    row.show_all();
    row
}

impl Ui {
    fn send(&self, msg: IpcMessage) {
        let _ = self.client.send(&msg);
    }

    /// The size to open with the next time. A maximized window keeps the
    /// size it had before.
    fn track_size(&self, window: &gtk::Window) {
        let mut size = self.size.get();
        size.maximized = window.is_maximized();
        if !size.maximized {
            let (width, height) = window.size();
            (size.width, size.height) = (width, height);
        }
        self.size.set(size);
    }

    fn save_layout(&self) {
        let (size, list) = (self.size.get(), self.list_width.get());
        crate::placement::keep(&self.layout_file, |state| {
            state.inbox = Some(size);
            state.inbox_list_width = list;
        });
    }

    /// The split was pulled to where the list is `wanted` wide.
    fn drag_split(&self, wanted: i32) {
        let panes = Panes::new(self.width.get(), Some(wanted));
        if panes.preview > 0 {
            self.list_width.set(Some(panes.list));
            self.arrange(panes);
        }
    }

    fn mail_menu(&self, row: &gtk::ListBoxRow, event: Option<&gtk::gdk::EventButton>) {
        self.list.select_row(Some(row));
        let Some(mail) = self.model.borrow().selected().cloned() else { return };
        let menu = gtk::Menu::new();
        for (text, domain) in mute_menu(&mail) {
            let item = gtk::MenuItem::with_label(&text);
            item.set_sensitive(domain.is_some());
            if let Some(domain) = domain {
                let msg = IpcMessage::InboxMute { account: mail.account.clone(), id: mail.id.clone(), domain };
                item.connect_activate(move |_| with_ui(send(msg.clone())));
            }
            menu.append(&item);
        }
        menu.show_all();
        match event {
            Some(event) => menu.popup_at_pointer(Some(event)),
            None => menu.popup_at_widget(row, gtk::gdk::Gravity::SouthWest, gtk::gdk::Gravity::NorthWest, None),
        }
        self.menu.replace(Some(menu));
    }

    fn refresh(&self) {
        self.status.set_text(REFRESHING);
        self.send(IpcMessage::InboxRefresh);
    }

    fn open(&self) {
        let mail = self.model.borrow().selected().cloned();
        if let Some(mail) = mail {
            self.send(IpcMessage::InboxOpenMail { account: mail.account, id: mail.id });
        }
    }

    fn reply(&self) {
        let mail = self.model.borrow().selected().cloned();
        if let Some(mail) = mail {
            self.send(IpcMessage::InboxReply { account: mail.account, id: mail.id });
        }
    }

    /// Whether the key was one of ours.
    fn key(&self, key: Key, control: bool, alt: bool) -> bool {
        let searching = self.model.borrow().searching();
        let Some(does) = shortcut(key, control, alt, self.search.has_focus(), searching) else { return false };
        match does {
            Shortcut::Next | Shortcut::Previous => {
                let index = self.model.borrow().neighbour(does == Shortcut::Next);
                if let Some(row) = index.and_then(|index| self.list.row_at_index(index as i32)) {
                    self.list.select_row(Some(&row));
                    row.grab_focus();
                    let at = row.allocation();
                    self.scroll.vadjustment().clamp_page(at.y().into(), (at.y() + at.height()).into());
                }
            }
            Shortcut::Open => self.open(),
            Shortcut::Reply => self.reply(),
            Shortcut::Search => self.search.grab_focus(),
            Shortcut::ClearSearch => {
                self.search.set_text("");
                self.focus_list();
            }
            Shortcut::FocusList => self.focus_list(),
            Shortcut::Account(0) => self.set_account(None),
            Shortcut::Account(n) => {
                let account = self.accounts.borrow().get(n - 1).map(|a| a.email.clone());
                if let Some(account) = account {
                    self.set_account(Some(account));
                }
            }
            Shortcut::Refresh => self.refresh(),
            Shortcut::Minimize => self.window.iconify(),
        }
        true
    }

    fn set_account(&self, account: Option<String>) {
        self.model.borrow_mut().set_account(account);
        self.render();
    }

    fn focus_list(&self) {
        match self.list.selected_row() {
            Some(row) => row.grab_focus(),
            None => self.list.grab_focus(),
        }
    }

    fn arrange(&self, panes: Panes) {
        self.panes.set(panes);
        let wide = panes.preview > 0;
        let narrow = panes.sidebar == 0;
        self.side.set_visible(!narrow);
        self.top.set_visible(narrow);
        self.head.set_visible(!narrow);
        self.status.set_margin_top(if narrow { 8 } else { 0 });
        self.top_refresh.set_visible(narrow);
        self.search.set_margin_end(if narrow { 4 } else { 12 });
        self.preview.set_visible(wide);
        self.split.set_visible(wide);
        self.list_pane.set_size_request(if wide { panes.list } else { -1 }, -1);
        self.list_pane.set_hexpand(!wide);
        // Longer lines are hard to read.
        self.mail.set_margin_end((panes.preview - 8 - 32 - 680).max(32));
        self.panel.set_margin_end(if narrow { 0 } else { 8 });
        self.panel.set_margin_bottom(if narrow { 0 } else { 8 });
        self.list.set_activate_on_single_click(!wide);
        let style = self.panel.style_context();
        for (class, on) in [("wide", wide), ("narrow", narrow)] {
            if on { style.add_class(class) } else { style.remove_class(class) }
        }
    }

    fn account_menu(&self, button: &gtk::Button) {
        let menu = gtk::Menu::new();
        let model = self.model.borrow();
        let accounts = self.accounts.borrow();
        for account in std::iter::once(None).chain(accounts.iter().map(|a| Some(a.email.as_str()))) {
            let count = badge(model.unread(account)).map(|count| format!("  ({count})")).unwrap_or_default();
            let name = account.map_or(ALL, |email| model.title_of(email));
            let item = gtk::CheckMenuItem::with_label(&format!("{name}{count}"));
            item.set_draw_as_radio(true);
            item.set_active(model.account() == account);
            let account = account.map(String::from);
            item.connect_activate(move |_| {
                with_ui(|ui| {
                    ui.model.borrow_mut().set_account(account.clone());
                    ui.render();
                });
            });
            menu.append(&item);
        }
        menu.show_all();
        // The button owns it.
        menu.set_attach_widget(Some(button));
        menu.popup_at_widget(button, gtk::gdk::Gravity::SouthWest, gtk::gdk::Gravity::NorthWest, None);
    }

    fn render(&self) {
        self.busy.set(true);
        self.render_nav();
        self.render_list();
        self.busy.set(false);
        self.render_preview();
    }

    fn render_nav(&self) {
        let model = self.model.borrow();
        self.menu_name.set_text(model.account().map_or(ALL, |email| model.title_of(email)));
        self.close_gmail.set_visible(model.gmail_open());
        self.top_close.set_visible(model.gmail_open());
        let accounts = model.accounts().to_vec();
        if *self.accounts.borrow() != accounts || self.nav.row_at_index(0).is_none() {
            let had_focus = self.nav.focus_child().is_some();
            self.nav.foreach(|row| self.nav.remove(row));
            self.nav.add(&nav_row(Icon::Inbox, ALL, None, model.unread(None)));
            for account in &accounts {
                let name = account_name(account, &accounts);
                self.nav.add(&nav_row(Icon::Person, name, Some(&account.email), account.unread));
            }
            *self.accounts.borrow_mut() = accounts;
            if had_focus {
                self.nav.grab_focus();
            }
        }
        let place = model
            .account()
            .and_then(|name| self.accounts.borrow().iter().position(|a| a.email == name))
            .map_or(0, |index| index as i32 + 1);
        self.nav.select_row(self.nav.row_at_index(place).as_ref());
    }

    fn render_list(&self) {
        let model = self.model.borrow();
        self.status.set_text(&list_status(&model));
        let empty = model.empty();
        if let Some((kind, title, help)) = empty {
            self.empty_icon.set(empty_icon(kind, model.state()));
            self.empty_sign.queue_draw();
            self.empty_title.set_text(title);
            self.empty_help.set_text(help);
        }
        self.empty.set_visible(empty.is_some());
        self.scroll.set_visible(empty.is_none());
        let today = local_time(now()).map(|t| t.day);
        let mails: Vec<Row> = model
            .mails()
            .iter()
            .map(|mail| (mail.clone(), model.is_fresh(mail), model.row_tag(mail).map(String::from)))
            .collect();
        let mut rows = self.rows.borrow_mut();
        if rows.0 != mails || rows.1 != today {
            let had_focus = self.list.focus_child().is_some();
            self.list.foreach(|row| self.list.remove(row));
            for row in &mails {
                self.list.add(&mail_row(row));
            }
            *rows = (mails, today);
            self.list.select_row(self.row(&model).as_ref());
            if had_focus {
                self.focus_list();
            }
        }
    }

    fn row(&self, model: &Model) -> Option<gtk::ListBoxRow> {
        self.list.row_at_index(model.selected_index()? as i32)
    }

    fn render_preview(&self) {
        let model = self.model.borrow();
        let mail = model.selected();
        self.mail.set_visible(mail.is_some());
        let Some(mail) = mail else { return };
        self.subject.set_text(&mail.subject);
        self.subject.set_tooltip_text(Some(&mail.subject));
        self.sender.set_text(&mail.sender);
        self.address.set_text(&mail.address);
        self.address.set_visible(!mail.address.is_empty() && mail.address != mail.sender);
        self.account.set_text(&model.account_line(mail));
        self.time.set_text(&full_time(mail.time));
        // Setting the same text again would drop what the user has selected.
        if self.text.text() != mail.snippet {
            self.text.set_text(&mail.snippet);
        }
        self.text.set_visible(!mail.snippet.is_empty());
        self.part.set_text(if mail.snippet.is_empty() { NO_TEXT } else { PART });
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
