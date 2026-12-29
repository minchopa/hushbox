use super::icon::Icon;
use super::model::{badge, short_name, Panes};
use super::*;
use crate::ipc_client::IpcClient;
use gtk::gdk::ModifierType;
use gtk::gdk_pixbuf::{InterpType, PixbufLoader};
use gtk::glib::{self, Propagation};
use gtk::pango::{EllipsizeMode, WrapMode};
use gtk::prelude::*;
use gtk::{cairo, Orientation};
use hushbox_core::inbox::{initial, tone, InboxMail, LocalTime};
use hushbox_core::ipc::IpcMessage;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The window's app id on Wayland. It is the name of the desktop file, so the
/// dock shows the window under the Hushbox icon.
const APP_ID: &str = "hushbox";
const LOGO: &[u8] = include_bytes!("../../icons/icon.png");

const CSS: &str = "
.hushbox, .hushbox .list-pane, .hushbox .list-pane list { background: @hbx_list; color: @hbx_ink; }
.hushbox scrolledwindow, .hushbox viewport { background: transparent; border: none; }
.hushbox headerbar { background: @hbx_side; border: none; border-bottom: 1px solid @hbx_line; box-shadow: none; min-height: 36px; padding: 0 8px; }
.hushbox headerbar .title { color: @hbx_dim; font-size: 90%; font-weight: 400; }
.hushbox .dim { color: @hbx_dim; }
.hushbox .small { font-size: 90%; }
.hushbox .strong { font-weight: 700; }
.hushbox .line { background: @hbx_line; min-width: 1px; min-height: 1px; }
.hushbox .pill { border-radius: 10px; padding: 1px 8px; font-size: 85%; font-weight: 700; background: @hbx_badge; color: @hbx_on_badge; }
.hushbox .pill.new { background: @hbx_tint; color: @hbx_on_tint; }

.hushbox .side { background: @hbx_side; }
.hushbox .brand { font-size: 135%; font-weight: 700; }
.hushbox .side list { background: transparent; }
.hushbox .side list row, .hushbox .side button {
  background: transparent; color: @hbx_ink; border: 1px solid transparent; border-radius: 7px; box-shadow: none; text-shadow: none;
  min-height: 24px; padding: 6px 10px; outline: none; font-weight: 400;
}
.hushbox .side list row:hover, .hushbox .side button:hover { background: @hbx_hover; }
.hushbox .side list row:selected { background: @hbx_here; font-weight: 700; }
.hushbox .side list row:focus:not(:selected), .hushbox .side button:focus { border-color: @hbx_mark; }

.hushbox .button {
  background: @hbx_control; color: @hbx_ink; border: 1px solid @hbx_line; border-radius: 7px;
  box-shadow: none; text-shadow: none; outline: none; min-height: 24px; padding: 4px 12px;
}
.hushbox .button.icon { min-width: 24px; padding: 4px; }
.hushbox .button.bare { background: transparent; border-color: transparent; font-weight: 700; padding: 4px 6px; }
.hushbox .button:hover { background: @hbx_hover; }
.hushbox .button.main { background: @hbx_fill; border-color: @hbx_fill; color: @hbx_on_fill; font-weight: 700; }
.hushbox .button.main:hover { background: shade(@hbx_fill, 1.12); }
.hushbox .button:focus { border-color: @hbx_mark; }
.hushbox .button.main:focus { border-color: @hbx_ink; }
.hushbox entry {
  background: @hbx_control; color: @hbx_ink; border: 1px solid @hbx_line; border-radius: 7px; box-shadow: none;
  min-height: 32px; padding: 0 9px; caret-color: @hbx_ink;
}
.hushbox entry image { color: @hbx_dim; }
.hushbox entry:focus { border-color: @hbx_mark; }
.hushbox entry selection { background: @hbx_fill; color: @hbx_on_fill; }

.hushbox .heading { font-size: 118%; font-weight: 700; }
.hushbox .list-pane list row {
  background: transparent; color: @hbx_ink; border-bottom: 1px solid @hbx_line; border-left: 3px solid transparent;
  padding: 11px 16px 11px 7px; outline: none;
}
.hushbox .list-pane list row:hover { background: @hbx_hover; }
.hushbox .list-pane.wide list row:selected, .hushbox .list-pane list row:selected:focus { background: @hbx_chosen; border-left-color: @hbx_mark; }
.hushbox .dot { background: @hbx_mark; border-radius: 4px; min-width: 7px; min-height: 7px; }
.hushbox .avatar { border-radius: 19px; min-width: 38px; min-height: 38px; font-size: 115%; }

.hushbox .preview { background: @hbx_preview; }
.hushbox .preview .subject { font-size: 155%; font-weight: 700; }
.hushbox .card { background: @hbx_card; border: 1px solid @hbx_line; border-radius: 9px; }
.hushbox .preview .text { font-size: 105%; }
.hushbox .preview label selection { background: @hbx_fill; color: @hbx_on_fill; }

.hushbox .sign { background: @hbx_chosen; color: @hbx_mark; border-radius: 28px; min-width: 56px; min-height: 56px; }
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
        ("side", look.side),
        ("list", look.list),
        ("preview", look.preview),
        ("card", look.card),
        ("hover", look.hover),
        ("line", look.line),
        ("control", look.control),
        ("ink", look.ink),
        ("dim", look.dim),
        ("mark", look.mark),
        ("fill", look.fill),
        ("on_fill", look.on_fill),
        ("chosen", look.chosen),
        ("here", look.here),
        ("badge", look.badge),
        ("on_badge", look.on_badge),
        ("tint", look.tint),
        ("on_tint", look.on_tint),
    ]
    .iter()
    .map(|(name, color)| format!("@define-color hbx_{name} #{color:06x};\n"))
    .collect();
    css += CSS;
    for (number, (ground, letter)) in look.tones.iter().enumerate() {
        css += &format!(".hushbox .tone{number} {{ background: #{ground:06x}; color: #{letter:06x}; }}\n");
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
    client: Arc<IpcClient>,
    window: gtk::Window,
    model: RefCell<Model>,
    panes: Cell<Panes>,
    /// The program changes a selection itself: no answer to it is needed.
    busy: Cell<bool>,

    side: gtk::Box,
    side_line: gtk::Box,
    nav: gtk::ListBox,
    close_gmail: gtk::Button,

    /// In place of the sidebar in a narrow window.
    top: gtk::Box,
    menu_name: gtk::Label,
    top_close: gtk::Button,

    search: gtk::Entry,
    list_pane: gtk::Box,
    count: gtk::Label,
    status: gtk::Label,
    scroll: gtk::ScrolledWindow,
    list: gtk::ListBox,
    empty: gtk::Box,
    empty_sign: gtk::DrawingArea,
    empty_icon: Rc<Cell<Icon>>,
    empty_title: gtk::Label,
    empty_help: gtk::Label,

    preview: gtk::Box,
    preview_line: gtk::Box,
    mail: gtk::Box,
    subject: gtk::Label,
    avatar: gtk::Label,
    sender: gtk::Label,
    address: gtk::Label,
    time: gtk::Label,
    account: gtk::Label,
    text: gtk::Label,
    part: gtk::Label,

    /// What the rows on screen were made of, and the day of their times.
    rows: RefCell<(Vec<(InboxMail, bool)>, Option<u32>)>,
    accounts: RefCell<Vec<(String, usize)>>,
}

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
    UI.with(|slot| *slot.borrow_mut() = Some(ui.clone()));
    ui.render();
    ui.arrange(Panes::new(SIZE.0));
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
    Ok(())
}

/// Draws the icon in the colour of the text around it.
fn icon_area(icon: Rc<Cell<Icon>>, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_size_request(size, size);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    area.connect_draw(move |area, context| {
        let color = area.style_context().color(area.state_flags());
        context.set_source_rgba(color.red(), color.green(), color.blue(), color.alpha());
        let scale = f64::from(size) / 24.0;
        context.translate(
            f64::from(area.allocated_width() - size) / 2.0,
            f64::from(area.allocated_height() - size) / 2.0,
        );
        context.scale(scale, scale);
        context.set_line_width(1.5 / scale);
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
    let content = row_of(if classes.is_empty() { 11 } else { 7 });
    if let Some(sign) = sign {
        content.add(&icon(sign, 18));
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

fn logo(size: i32) -> gtk::Image {
    let image = gtk::Image::new();
    let loader = PixbufLoader::new();
    if loader.write(LOGO).and_then(|()| loader.close()).is_ok() {
        let picture = loader.pixbuf();
        let show = move |image: &gtk::Image| {
            let scale = image.scale_factor();
            let sized = picture.as_ref().and_then(|p| p.scale_simple(size * scale, size * scale, InterpType::Hyper));
            image.set_from_surface(sized.and_then(|p| p.create_surface(scale, None::<&gtk::gdk::Window>)).as_ref());
        };
        show(&image);
        image.connect_scale_factor_notify(show);
    }
    image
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

fn build(client: &Arc<IpcClient>) -> Ui {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(SIZE.0, SIZE.1);
    window.style_context().add_class("hushbox");
    window.set_icon_name(Some(APP_ID));
    let header = gtk::HeaderBar::new();
    header.set_title(Some("Hushbox"));
    header.set_show_close_button(true);
    window.set_titlebar(Some(&header));

    // The sidebar.
    let brand = row_of(9);
    brand.set_margin_start(10);
    brand.set_margin_bottom(16);
    brand.add(&logo(28));
    brand.add(&label("Hushbox", &["brand"]));
    let nav = gtk::ListBox::new();
    nav.set_selection_mode(gtk::SelectionMode::Browse);
    nav.set_header_func(Some(Box::new(|row, _| {
        let title = (row.index() == 1 && row.header().is_none()).then(|| label(ACCOUNTS, &["dim", "small"]));
        if let Some(title) = title {
            title.set_margin_start(11);
            title.set_margin_top(18);
            title.set_margin_bottom(6);
            title.show();
            row.set_header(Some(&title));
        }
    })));
    nav.connect_row_selected(|_, row| {
        let Some(index) = row.map(|row| row.index()) else { return };
        with_ui(|ui| {
            if !ui.busy.get() {
                let account = ui.accounts.borrow().get((index as usize).wrapping_sub(1)).map(|(name, _)| name.clone());
                ui.model.borrow_mut().set_account(account);
                ui.render();
            }
        });
    });
    let close_gmail = button(Some(Icon::Close), CLOSE_GMAIL, CLOSE_GMAIL, &[]);
    let open_gmail = button(Some(Icon::External), OPEN_GMAIL, OPEN_GMAIL, &[]);
    let settings = button(Some(Icon::Gear), SETTINGS, SETTINGS, &[]);
    let side = column_of(2, "side");
    side.set_size_request(Panes::new(SIZE.0).sidebar - 1, -1);
    let inner = column_of(2, "");
    inner.set_border_width(12);
    inner.pack_start(&brand, false, false, 0);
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
    menu.connect_clicked(|menu| with_ui(|ui| ui.account_menu(menu)));
    menu.set_halign(gtk::Align::Start);
    let top_settings = button(Some(Icon::Gear), "", SETTINGS, &["button", "icon"]);
    let top_close = button(None, CLOSE_GMAIL, CLOSE_GMAIL, &["button"]);
    let top_open = button(None, OPEN_GMAIL, OPEN_GMAIL, &["button", "main"]);
    let top = row_of(6);
    top.set_margin_top(10);
    top.set_margin_start(10);
    top.set_margin_end(14);
    top.pack_start(&menu, true, true, 0);
    top.pack_start(on_click(&top_settings, send(IpcMessage::SettingsRequest)), false, false, 0);
    top.pack_start(on_click(&top_close, send(IpcMessage::InboxCloseGmail)), false, false, 0);
    top.pack_start(on_click(&top_open, send(IpcMessage::InboxOpenGmail)), false, false, 0);
    top.show_all();

    // The toolbar.
    let search = gtk::Entry::new();
    search.set_placeholder_text(Some(SEARCH));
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
    let refresh = button(Some(Icon::Refresh), "", REFRESH, &["button", "icon"]);
    let toolbar = row_of(8);
    toolbar.set_margin_top(12);
    toolbar.set_margin_bottom(12);
    toolbar.set_margin_start(16);
    toolbar.set_margin_end(14);
    toolbar.pack_start(&search, false, true, 0);
    toolbar.pack_start(on_click(&refresh, Ui::refresh), false, false, 0);

    // The list.
    let count = whole("", &["pill"]);
    let status = label("", &["dim", "small"]);
    status.set_xalign(1.0);
    let head = row_of(8);
    head.set_margin_start(16);
    head.set_margin_end(16);
    head.set_margin_top(11);
    head.set_margin_bottom(11);
    head.pack_start(&whole(TITLE, &["heading"]), false, false, 0);
    head.pack_start(&count, false, false, 0);
    head.pack_start(&status, true, true, 0);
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
    // It paints the ground below the last mail: a viewport leaves that black
    // on some desktops.
    let ground = column_of(0, "list-pane");
    ground.add(&list);
    let scroll = scrolled(&ground);
    scroll.show_all();
    let centered = |classes: &[&str]| {
        let label = whole("", classes);
        label.set_line_wrap(true);
        label.set_justify(gtk::Justification::Center);
        label.set_xalign(0.5);
        label
    };
    let empty_icon = Rc::new(Cell::new(Icon::Wait));
    let empty_sign = icon_area(empty_icon.clone(), 26);
    let sign = gtk::Box::new(Orientation::Vertical, 0);
    sign.set_halign(gtk::Align::Center);
    sign.style_context().add_class("sign");
    sign.pack_start(&empty_sign, true, true, 0);
    let (empty_title, empty_help) = (centered(&["empty-title"]), centered(&["dim"]));
    empty_help.set_max_width_chars(30);
    let empty_open = button(None, OPEN_GMAIL, OPEN_GMAIL, &["button", "main"]);
    empty_open.set_halign(gtk::Align::Center);
    let empty = column_of(12, "");
    empty.set_border_width(24);
    empty.set_valign(gtk::Align::Center);
    empty.add(&sign);
    empty.add(&empty_title);
    empty.add(&empty_help);
    empty.add(on_click(&empty_open, send(IpcMessage::InboxOpenGmail)));
    empty.show_all();
    let list_pane = column_of(0, "list-pane");
    list_pane.pack_start(&head, false, false, 0);
    list_pane.pack_start(&line(), false, false, 0);
    list_pane.pack_start(&scroll, true, true, 0);
    list_pane.pack_start(&empty, true, true, 0);

    // The preview.
    let subject = label("", &["subject"]);
    subject.set_line_wrap(true);
    subject.set_line_wrap_mode(WrapMode::WordChar);
    subject.set_lines(2);
    let open_mail = button(Some(Icon::External), OPEN_MAIL, OPEN_MAIL, &["button", "main"]);
    let reply = button(Some(Icon::Reply), REPLY, REPLY_HELP, &["button"]);
    let subject_row = row_of(8);
    subject_row.pack_start(&subject, true, true, 0);
    for button in [on_click(&open_mail, Ui::open), on_click(&reply, Ui::reply)] {
        button.set_valign(gtk::Align::Start);
        subject_row.pack_start(button, false, false, 0);
    }
    let avatar = whole("", &["avatar"]);
    avatar.set_xalign(0.5);
    let (sender, address) = (label("", &["strong"]), label("", &["dim", "small"]));
    let account = label("", &["dim", "small"]);
    let time = whole("", &["dim", "small"]);
    time.set_valign(gtk::Align::Start);
    let names = column_of(2, "");
    names.add(&sender);
    names.add(&address);
    names.add(&account);
    let from = row_of(13);
    from.set_border_width(18);
    avatar.set_valign(gtk::Align::Start);
    from.pack_start(&avatar, false, false, 0);
    from.pack_start(&names, true, true, 0);
    from.pack_start(&time, false, false, 0);
    let paragraph = |classes: &[&str]| {
        let label = whole("", classes);
        label.set_line_wrap(true);
        label.set_line_wrap_mode(WrapMode::WordChar);
        label.set_yalign(0.0);
        label
    };
    let (text, part) = (paragraph(&["text"]), paragraph(&["dim", "small"]));
    text.set_selectable(true);
    // Only the mouse gets there: a selected text would look like a mistake.
    text.set_can_focus(false);
    let body = column_of(18, "");
    body.set_border_width(18);
    body.add(&text);
    body.add(&part);
    let card = column_of(0, "card");
    card.add(&from);
    card.add(&line());
    card.add(&body);
    let mail = column_of(18, "");
    mail.set_border_width(20);
    mail.add(&subject_row);
    mail.add(&card);
    mail.show_all();
    let ground = column_of(0, "preview");
    ground.add(&mail);
    let preview = column_of(0, "preview");
    let preview_scroll = scrolled(&ground);
    preview_scroll.show_all();
    preview.pack_start(&preview_scroll, true, true, 0);

    let body = row_of(0);
    let preview_line = line();
    body.pack_start(&list_pane, false, true, 0);
    body.pack_start(&preview_line, false, false, 0);
    body.pack_start(&preview, true, true, 0);
    let main = column_of(0, "list-pane");
    main.pack_start(&top, false, false, 0);
    main.pack_start(&toolbar, false, false, 0);
    main.pack_start(&line(), false, false, 0);
    main.pack_start(&body, true, true, 0);
    let side_line = line();
    let root = row_of(0);
    root.pack_start(&side, false, false, 0);
    root.pack_start(&side_line, false, false, 0);
    root.pack_start(&main, true, true, 0);
    // The panes of a wide window must not keep it wide. The panes change after
    // the layout that asked for it, never inside it.
    let frame = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    frame.set_policy(gtk::PolicyType::External, gtk::PolicyType::External);
    frame.set_size_request(MIN_SIZE.0, MIN_SIZE.1);
    frame.add(&root);
    frame.connect_size_allocate(|_, area| {
        let panes = Panes::new(area.width());
        with_ui(|ui| {
            if ui.panes.get() != panes {
                on_ui(move |ui| ui.arrange(panes));
            }
        });
    });
    window.add(&frame);
    for part in [&toolbar, &head, &body, &main, &root] {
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
            if ui.model.borrow_mut().seen() {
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
    window.connect_key_press_event(|_, event| {
        let control = event.state().contains(ModifierType::CONTROL_MASK);
        let key = event.keyval().name().map(|k| k.to_ascii_lowercase()).unwrap_or_default();
        let mut used = false;
        with_ui(|ui| used = ui.key(control, &key));
        if used { Propagation::Stop } else { Propagation::Proceed }
    });
    Ui {
        client: client.clone(),
        window,
        model: RefCell::default(),
        panes: Cell::new(Panes::new(0)),
        busy: Cell::new(false),
        side,
        side_line,
        nav,
        close_gmail,
        top,
        menu_name,
        top_close,
        search,
        list_pane,
        count,
        status,
        scroll,
        list,
        empty,
        empty_sign,
        empty_icon,
        empty_title,
        empty_help,
        preview,
        preview_line,
        mail,
        subject,
        avatar,
        sender,
        address,
        time,
        account,
        text,
        part,
        rows: RefCell::default(),
        accounts: RefCell::default(),
    }
}

fn count_label(label: &gtk::Label, count: usize) {
    let text = badge(count);
    label.set_visible(text.is_some());
    label.set_text(&text.unwrap_or_default());
}

fn nav_row(sign: Icon, name: &str, help: Option<&str>, count: usize) -> gtk::ListBoxRow {
    let content = row_of(10);
    content.pack_start(&icon(sign, 18), false, false, 0);
    let text = label(name, &[]);
    text.set_tooltip_text(help);
    content.pack_start(&text, true, true, 0);
    let row = gtk::ListBoxRow::new();
    if let Some(count) = badge(count) {
        content.pack_start(&whole(&count, &["pill"]), false, false, 0);
    }
    row.add(&content);
    row.show_all();
    row
}

fn set_tone(label: &gtk::Label, sender: &str) {
    label.set_text(&initial(sender));
    let style = label.style_context();
    for number in 0..TONES {
        style.remove_class(&format!("tone{number}"));
    }
    style.add_class(&format!("tone{}", tone(sender)));
}

fn mail_row(mail: &InboxMail, fresh: bool) -> gtk::ListBoxRow {
    let dot = gtk::Box::new(Orientation::Horizontal, 0);
    dot.set_valign(gtk::Align::Center);
    dot.style_context().add_class("dot");
    let avatar = whole("", &["avatar"]);
    avatar.set_xalign(0.5);
    set_tone(&avatar, &mail.sender);

    let first = row_of(8);
    first.pack_start(&label(&mail.sender, &["strong"]), true, true, 0);
    first.pack_start(&whole(&mail_time(mail.time), &["dim", "small"]), false, false, 0);
    let second = row_of(8);
    second.pack_start(&label(&mail.subject, &[]), true, true, 0);
    if fresh {
        second.pack_start(&whole(NEW, &["pill", "new"]), false, false, 0);
    }
    let lines = column_of(3, "");
    lines.set_margin_start(5);
    lines.add(&first);
    lines.add(&second);
    lines.add(&label(&mail.snippet, &["dim", "small"]));
    let content = row_of(7);
    content.pack_start(&dot, false, false, 0);
    content.pack_start(&avatar, false, false, 0);
    content.pack_start(&lines, true, true, 0);
    let row = gtk::ListBoxRow::new();
    row.add(&content);
    row.show_all();
    row
}

impl Ui {
    fn send(&self, msg: IpcMessage) {
        let _ = self.client.send(&msg);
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
    fn key(&self, control: bool, key: &str) -> bool {
        match (control, key) {
            (true, "w") => self.window.iconify(),
            (true, "r") | (false, "f5") => self.refresh(),
            (true, "q") => self.send(IpcMessage::QuitRequest),
            (true, "f") => self.search.grab_focus(),
            (false, "escape") if self.search.has_focus() => {
                self.search.set_text("");
                self.focus_list();
            }
            (false, "down") if self.search.has_focus() => self.focus_list(),
            _ => return false,
        }
        true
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
        self.side.set_visible(panes.sidebar > 0);
        self.side_line.set_visible(panes.sidebar > 0);
        self.top.set_visible(panes.sidebar == 0);
        self.preview.set_visible(wide);
        self.preview_line.set_visible(wide);
        self.list_pane.set_size_request(if wide { panes.list } else { -1 }, -1);
        self.list_pane.set_hexpand(!wide);
        // As wide as the list, with the button beside it.
        self.search.set_size_request(if wide { panes.list - 74 } else { -1 }, -1);
        self.search.set_hexpand(!wide);
        self.list.set_activate_on_single_click(!wide);
        let style = self.list_pane.style_context();
        if wide { style.add_class("wide") } else { style.remove_class("wide") }
    }

    fn account_menu(&self, button: &gtk::Button) {
        let menu = gtk::Menu::new();
        let model = self.model.borrow();
        let accounts = self.accounts.borrow();
        for account in std::iter::once(None).chain(accounts.iter().map(|(name, _)| Some(name.as_str()))) {
            let count = badge(model.unread(account)).map(|count| format!("  ({count})")).unwrap_or_default();
            let item = gtk::CheckMenuItem::with_label(&format!("{}{count}", account.unwrap_or(ALL)));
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
        self.menu_name.set_text(model.account().unwrap_or(ALL));
        self.close_gmail.set_visible(model.gmail_open());
        self.top_close.set_visible(model.gmail_open());
        let accounts: Vec<(String, usize)> = model
            .state()
            .map(|state| state.accounts.iter().map(|a| (a.email.clone(), a.unread)).collect())
            .unwrap_or_default();
        if *self.accounts.borrow() != accounts || self.nav.row_at_index(0).is_none() {
            let had_focus = self.nav.focus_child().is_some();
            self.nav.foreach(|row| self.nav.remove(row));
            self.nav.add(&nav_row(Icon::Inbox, ALL, None, model.unread(None)));
            for (name, unread) in &accounts {
                self.nav.add(&nav_row(Icon::Person, short_name(name, &accounts), Some(name), *unread));
            }
            *self.accounts.borrow_mut() = accounts;
            if had_focus {
                self.nav.grab_focus();
            }
        }
        let place = model
            .account()
            .and_then(|name| self.accounts.borrow().iter().position(|(account, _)| account == name))
            .map_or(0, |index| index as i32 + 1);
        self.nav.select_row(self.nav.row_at_index(place).as_ref());
    }

    fn render_list(&self) {
        let model = self.model.borrow();
        count_label(&self.count, model.count());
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
        let mails: Vec<_> = model.mails().iter().map(|mail| (mail.clone(), model.is_fresh(mail))).collect();
        let mut rows = self.rows.borrow_mut();
        if rows.0 != mails || rows.1 != today {
            let had_focus = self.list.focus_child().is_some();
            self.list.foreach(|row| self.list.remove(row));
            for (mail, fresh) in &mails {
                self.list.add(&mail_row(mail, *fresh));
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
        set_tone(&self.avatar, &mail.sender);
        self.sender.set_text(&mail.sender);
        self.address.set_text(&mail.address);
        self.address.set_visible(!mail.address.is_empty() && mail.address != mail.sender);
        self.account.set_text(&format!("받은 계정: {}", mail.account));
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
