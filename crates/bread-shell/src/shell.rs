//! What the bar and panel show, and what happens when they are used.

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::Result;
use calloop::RegistrationToken;
use chrono::{Datelike, Local, Timelike};
use knead_ipc::Scene;
use resvg::{tiny_skia, usvg};
use serde_json::{Value, json};
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel,
    platform::{Key, WindowEvent, software_renderer::MinimalSoftwareWindow},
};

use knead_core::tree::Side;

use crate::{
    Act, Bar, Day, Group, Hints, Item, Message, Note, Panel, SceneCard, SceneTile, Sender, Sheet,
    Showing, Space, Theme, Toast,
    find::{self, Hit},
    host::{App, Host, Place, widen},
    keep, knead,
    notices::{self, Notice},
    scenes,
    system::{self, Topic},
};

mod auto;
mod desks;
mod hold;
mod live;
mod paper;
mod share;
mod shot;
mod widgets;

pub use desks::Seen;
pub use shot::Line;

pub use shot::from_ppm;

const BAR: &str = "bread-shell";
const PANEL: &str = "bread-shell-panel";
const HINTS: &str = "bread-shell-hints";
const TOAST: &str = "bread-shell-toast";
const TOAST_WIDTH: u32 = 340;
/// Notifications we made ourselves are numbered from here.
const OURS: u32 = 1 << 31;
const HISTORY: usize = 50;
const SAMPLES: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    Minute,
    Vitals,
    /// Every second or two, while something on show needs it.
    Second,
    Toast,
    Level,
    Disarm,
    Files,
    Peek,
    Desk,
}

type Window = Rc<MinimalSoftwareWindow>;
type HostOf = Host<Shell>;

struct Timer {
    end: Instant,
    total: Duration,
    /// What was left when it was paused.
    paused: Option<Duration>,
}

impl Timer {
    fn left(&self) -> Duration {
        self.paused
            .unwrap_or_else(|| self.end.saturating_duration_since(Instant::now()))
    }
}

pub struct Shell {
    to: Sender,
    /// Not shown: it holds what the bars of all screens have in common.
    bar: Bar,
    bars: Vec<(String, Bar)>,
    /// The screen the panel was opened on.
    open_on: String,
    panel: Panel,
    panel_window: Window,
    toast: Toast,
    toast_window: Window,
    hints: Hints,
    hints_window: Window,

    view: String,
    /// The middle of what the panel rises from.
    anchor: f32,
    panel_at: (i32, i32),
    state: Value,
    busy: HashSet<Topic>,
    again: HashSet<Topic>,
    ticking: bool,

    sound: system::Sound,
    heard: bool,
    wifi: system::Wifi,
    asking: String,
    trouble: String,
    bt: (bool, Vec<system::Device>),
    battery: Option<system::Battery>,
    load: system::Load,
    history: (Vec<f32>, Vec<f32>),
    media: Option<system::Media>,
    media_at: Instant,
    armed: String,

    bus: Option<zbus::blocking::Connection>,
    notices: Vec<Notice>,
    showing: Option<Notice>,
    toast_end: Option<RegistrationToken>,
    level_end: Option<RegistrationToken>,
    quiet: bool,
    next: u32,
    timer: Option<Timer>,

    apps: Vec<find::App>,
    icons: HashMap<String, Image>,
    /// Where the chosen icon theme keeps the icons of apps.
    icon_folders: Vec<PathBuf>,
    /// When the last sound began.
    sounded: Option<Instant>,
    query: String,
    files: (String, Vec<Hit>),
    web: (String, Vec<Hit>),
    hits: Vec<Hit>,
    selected: usize,
    clips: Vec<keep::Clip>,
    clip_filter: &'static str,
    note: String,
    note_kind: String,
    /// The note that the pad changes, if it is not a new one.
    changing: Option<keep::Kept>,
    /// Its reminder is to go.
    timeless: bool,
    kept: Vec<keep::Kept>,
    kept_filter: &'static str,
    kept_trouble: String,
    /// The note that is removed if it is asked for once more.
    doomed: String,
    /// Reminders that went off and were not answered. The first is on show.
    due: Vec<keep::Due>,
    /// The apps that the user was asked to report, when, and with which notice.
    asked: Vec<(String, Instant, u32)>,
    scenes: Vec<Scene>,
    scene_trouble: String,
    shots: shot::Shots,
    papers: paper::Papers,
    share: share::Share,
    held: hold::Held,
    /// Which of the things beside the clock is open.
    live: String,
    recording: Option<live::Recording>,
    build: Option<widgets::Build>,
    downloads: Vec<crate::web::Download>,
    /// The window of breadweb that is listened to.
    browser: Option<u64>,
    peek: live::Peek,
    watched: desks::Watched,
    auto: auto::Automations,
    look: Value,
}

fn list<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// `old` with these items in it. What is shown for each is kept, and with it
/// the place of the keyboard.
fn renew<T: Clone + PartialEq + 'static>(old: ModelRc<T>, items: Vec<T>) -> ModelRc<T> {
    let Some(rows) = old.as_any().downcast_ref::<VecModel<T>>() else {
        return list(items);
    };
    while rows.row_count() > items.len() {
        rows.remove(rows.row_count() - 1);
    }
    for (n, item) in items.into_iter().enumerate() {
        match rows.row_data(n) {
            Some(now) if now == item => {}
            Some(_) => rows.set_row_data(n, item),
            None => rows.push(item),
        }
    }
    old
}

fn colour(text: &str) -> Option<Color> {
    let n = u32::from_str_radix(text.strip_prefix("rgba(")?.strip_suffix(')')?, 16).ok()?;
    let [r, g, b, a] = n.to_be_bytes();
    Some(Color::from_argb_u8(a, r, g, b))
}

fn item(id: impl Into<SharedString>, icon: &str, title: &str) -> Item {
    Item {
        id: id.into(),
        icon: icon.into(),
        title: title.into(),
        ..Item::default()
    }
}

fn short(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let kept: String = text.chars().take(most - 1).collect();
    format!("{}\u{2026}", kept.trim_end())
}

fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn picture(path: &Path, size: u32) -> Option<Image> {
    if path.extension().is_some_and(|e| e == "svg") {
        return drawing(path, size);
    }
    let image = image::open(path).ok()?.thumbnail(size, size).into_rgba8();
    let (w, h) = image.dimensions();
    let pixels = slint::SharedPixelBuffer::clone_from_slice(image.as_raw(), w, h);
    Some(Image::from_rgba8(pixels))
}

fn drawing(path: &Path, size: u32) -> Option<Image> {
    let text = std::fs::read(path).ok()?;
    let tree = usvg::Tree::from_data(&text, &usvg::Options::default()).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = size as f32 / w.max(h);
    let mut pixels = tiny_skia::Pixmap::new(size, size)?;
    let middle = |side: f32| (size as f32 - side * scale) / 2.0;
    let to = tiny_skia::Transform::from_scale(scale, scale).post_translate(middle(w), middle(h));
    resvg::render(&tree, to, &mut pixels.as_mut());
    let pixels = slint::SharedPixelBuffer::clone_from_slice(pixels.data(), size, size);
    Some(Image::from_rgba8_premultiplied(pixels))
}

/// Start something that outlives us, without leaving a zombie.
/// Ask the open breadcode window to show a session; start one if it is not open.
fn open_breadcode(session: &str) {
    let ask = || -> Option<()> {
        use std::io::Write;
        let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
        let mut stream = std::os::unix::net::UnixStream::connect(
            std::path::Path::new(&dir).join("breadcode/window.sock"),
        )
        .ok()?;
        stream
            .set_write_timeout(Some(Duration::from_secs(1)))
            .ok()?;
        writeln!(stream, "{}", json!({"request": "open", "session": session})).ok()?;
        Some(())
    };
    if ask().is_none() {
        launch(&["breadcode", "--session", session]);
    }
}

fn launch(command: &[&str]) {
    let status = Command::new("setsid")
        .arg("-f")
        .args(command)
        .stdin(Stdio::null())
        .status();
    if let Err(error) = status {
        tracing::warn!("{command:?}: {error}");
    }
}

fn copy(kind: Option<&str>, bytes: &[u8]) {
    let mut command = Command::new("wl-copy");
    if let Some(kind) = kind {
        command.args(["--type", kind]);
    }
    let child = command.stdin(Stdio::piped()).spawn();
    let written = child.and_then(|mut child| {
        if let Some(mut input) = child.stdin.take() {
            input.write_all(bytes)?;
        }
        child.wait()
    });
    if let Err(error) = written {
        tracing::warn!("wl-copy: {error}");
    }
}

/// Pass on what is done in a window.
fn wire(act: &Act, to: &Sender) {
    let sender = to.clone();
    act.on_run(move |what| {
        let _ = sender.send(Message::Run(what.into()));
    });
    let sender = to.clone();
    act.on_edit(move |what, text| {
        let _ = sender.send(Message::Edit(what.into(), text.into()));
    });
    let sender = to.clone();
    act.on_slide(move |what, value| {
        let _ = sender.send(Message::Slide(what.into(), value));
    });
    let sender = to.clone();
    act.on_at(move |what, x, y| {
        let _ = sender.send(Message::At(what.into(), x, y));
    });
}

fn bar_on(screen: &str) -> String {
    format!("{BAR} {screen}")
}

/// What one part of the shell looks like, if it differs from the rest.
fn dressed<'a>(all: &'a Value, part: &str) -> &'a Value {
    all["dressed"].get(part).unwrap_or(all)
}

/// The workspaces the bar has: the ones with windows, and the one in use.
fn shown_spaces(screen: &Value) -> impl Iterator<Item = &Value> {
    let all = screen["workspaces"].as_array().into_iter().flatten();
    all.filter(|s| s["active"] == true || s["windows"].as_array().is_some_and(|w| !w.is_empty()))
}

/// The screen that is being used.
fn active_screen(state: &Value) -> String {
    let screens = state["screens"].as_array();
    let active = screens.and_then(|s| s.iter().find(|s| s["active"] == true));
    let name = active.and_then(|s| s["name"].as_str());
    name.unwrap_or_default().to_owned()
}

impl Shell {
    pub fn start(host: &mut HostOf, to: Sender) -> Result<Self> {
        let (bar, _) = crate::host::component(Bar::new)?;
        let (panel, panel_window) = crate::host::component(Panel::new)?;
        let (toast, toast_window) = crate::host::component(Toast::new)?;
        let (hints, hints_window) = crate::host::component(Hints::new)?;
        panel.show()?;
        toast.show()?;
        hints.show()?;
        for act in [panel.global::<Act>(), toast.global::<Act>()] {
            wire(&act, &to);
        }
        let bus = notices::serve(to.clone())
            .map_err(|error| tracing::info!("not showing notifications: {error}"))
            .ok();
        system::watch(&to);
        let mut shell = Self {
            bar,
            bars: Vec::new(),
            open_on: String::new(),
            panel,
            panel_window,
            toast,
            toast_window,
            hints,
            hints_window,
            scenes: scenes::load(),
            scene_trouble: String::new(),
            shots: shot::Shots::default(),
            papers: paper::Papers::default(),
            share: share::Share::default(),
            held: hold::Held::default(),
            live: String::new(),
            recording: None,
            build: None,
            downloads: Vec::new(),
            browser: None,
            peek: live::Peek::default(),
            auto: auto::Automations::default(),
            look: Value::Null,
            view: String::new(),
            anchor: 0.0,
            panel_at: (0, 0),
            state: Value::Null,
            busy: HashSet::new(),
            again: HashSet::new(),
            ticking: false,
            sound: system::Sound::default(),
            heard: false,
            wifi: system::Wifi::default(),
            asking: String::new(),
            trouble: String::new(),
            bt: (false, Vec::new()),
            battery: None,
            load: system::Load::default(),
            history: (vec![0.0; SAMPLES], vec![0.0; SAMPLES]),
            media: None,
            media_at: Instant::now(),
            armed: String::new(),
            bus,
            notices: Vec::new(),
            showing: None,
            toast_end: None,
            level_end: None,
            quiet: false,
            next: OURS,
            timer: None,
            apps: Vec::new(),
            icons: HashMap::new(),
            icon_folders: Vec::new(),
            sounded: None,
            query: String::new(),
            files: (String::new(), Vec::new()),
            web: (String::new(), Vec::new()),
            hits: Vec::new(),
            selected: 0,
            clips: Vec::new(),
            clip_filter: "All",
            note: String::new(),
            note_kind: String::new(),
            changing: None,
            timeless: false,
            kept: Vec::new(),
            kept_filter: "Open",
            kept_trouble: String::new(),
            doomed: String::new(),
            due: Vec::new(),
            asked: Vec::new(),
            watched: desks::Watched::default(),
            to,
        };
        shell.match_screens(host)?;
        if let Ok(Some(settings)) = knead::ask(&json!({ "request": "settings" })) {
            shell.settings(host, &settings);
        }
        for topic in [
            Topic::Sound,
            Topic::Wifi,
            Topic::Bluetooth,
            Topic::Battery,
            Topic::Media,
        ] {
            shell.read(topic);
        }
        shell.to.job(|| Message::Apps(find::apps()));
        shell.auto.habits = crate::habits::Habits::load();
        crate::breadd::follow(shell.to.clone());
        keep::follow(shell.to.clone());
        shell.start_papers();
        shell.minute(host);
        shell.vitals(host);
        Ok(shell)
    }

    fn settings(&mut self, host: &mut HostOf, all: &Value) {
        if self.look["icon_theme"] != all["icon_theme"] {
            let name = all["icon_theme"].as_str().unwrap_or("");
            self.icon_folders = find::icon_folders(name);
            self.icons.clear();
        }
        self.look = all.clone();
        let side = match all["bar_position"].as_str() {
            Some("bottom") => Side::Bottom,
            Some("left") => Side::Left,
            Some("right") => Side::Right,
            _ => Side::Top,
        };
        host.set_bar(self.bar_depth(), side);
        for (_, bar) in &self.bars {
            bar.set_upright(self.upright());
            Self::paint(&bar.global::<Theme>(), dressed(all, "bar"));
        }
        for (theme, part) in [
            (self.panel.global::<Theme>(), "panel"),
            (self.toast.global::<Theme>(), "notices"),
            (self.hints.global::<Theme>(), "hints"),
        ] {
            Self::paint(&theme, dressed(all, part));
        }
        self.paint_shots();
    }

    /// The bar is on the left or right.
    fn upright(&self) -> bool {
        self.look["bar_position"] == "left" || self.look["bar_position"] == "right"
    }

    fn bar_depth(&self) -> u32 {
        let (name, usual) = match self.upright() {
            true => ("bar_width", 56.0),
            false => ("bar_height", 40.0),
        };
        self.look[name].as_f64().unwrap_or(usual).round() as u32
    }

    /// How long the bar is.
    fn bar_length(&self, host: &HostOf) -> i32 {
        if self.upright() {
            host.height
        } else {
            host.width
        }
    }

    fn paint(theme: &Theme, all: &Value) {
        // Each is called what Knead calls it.
        macro_rules! take {
            ($read:expr; $($set:ident,)*) => {
                $(if let Some(value) = $read(&all[&stringify!($set)[4..]]) {
                    theme.$set(value);
                })*
            };
        }
        let paint = |v: &Value| v.as_str().and_then(colour);
        if let Some(value) = paint(&all["panel_colour"]) {
            theme.set_bg(value);
        }
        if let Some(value) = paint(&all["text_colour"]) {
            theme.set_fg(value);
        }
        if let Some(value) = paint(&all["active_border"]) {
            theme.set_accent(value);
        }
        if let Some(value) = paint(&all["on_accent"]) {
            theme.set_on(value);
        }
        take! { paint;
            set_raise,
            set_raise2,
            set_mute,
            set_red,
            set_amber,
            set_green,
            set_blue,
            set_pink,
            set_teal,
            set_shade,
            set_backdrop,
            set_bare,
            set_mark_hide,
            set_on_red,
            set_button_hover,
            set_scene_tile,
            set_slider_fill,
            set_line_rest,
            set_line_hover,
        }
        take! { |v: &Value| v.as_f64().map(|n| n as f32);
            set_text_badge,
            set_text_note,
            set_text_label,
            set_text_body,
            set_text_clock,
            set_text_input,
            set_text_heading,
            set_text_display,
            set_text_cursor,
            set_radius_hairline,
            set_radius_dot,
            set_radius_bar,
            set_radius_mark,
            set_radius_key,
            set_radius_tile,
            set_radius_chip,
            set_radius_control,
            set_radius_circle,
            set_radius_row,
            set_radius_card,
            set_radius_panel,
            set_space_none,
            set_space_adjacent,
            set_space_tighter,
            set_space_tight,
            set_space_compact,
            set_space_snug,
            set_space_small,
            set_space_base,
            set_space_medium,
            set_space_large,
            set_space_wider,
            set_space_wide,
            set_space_section,
            set_space_gutter,
            set_space_hints,
            set_space_hints_column,
            set_space_note_action,
            set_border_none,
            set_border_thin,
            set_border_card,
            set_border_focus,
            set_border_strong,
            set_opacity_ring,
            set_bar_height,
            set_bar_width,
            set_size_button,
            set_size_button_small,
            set_size_row,
            set_size_field,
            set_size_tile,
            set_size_bar_item,
            set_touch_target,
            set_icon_line,
        }
        take! { |v: &Value| v.as_str().map(SharedString::from);
            set_font,
            set_mono,
        }
        take! { Value::as_bool;
            set_day,
        }
        let own = all["glyphs"].as_object().cloned().unwrap_or_default();
        let mut hash = DefaultHasher::new();
        for (name, drawing) in &own {
            (name, drawing.as_str()).hash(&mut hash);
        }
        let turn = if own.is_empty() {
            0
        } else {
            hash.finish() as i32 | 1
        };
        if theme.get_glyphs() != turn {
            theme.on_glyph(move |name, _| {
                let drawing = own.get(name.as_str()).and_then(Value::as_str);
                drawing.unwrap_or_default().into()
            });
            theme.set_glyphs(turn);
        }
    }

    fn icon(&mut self, name: &str) -> Image {
        if let Some(image) = self.icons.get(name) {
            return image.clone();
        }
        let image = find::icon_file(name, &self.icon_folders)
            .and_then(|path| picture(&path, find::ICON as u32))
            .unwrap_or_default();
        self.icons.insert(name.to_owned(), image.clone());
        image
    }

    /// An app's icon, from the name its windows use.
    fn icon_of(&mut self, class: &str) -> Image {
        let low = class.to_lowercase();
        let app = self
            .apps
            .iter()
            .find(|a| a.icon.to_lowercase() == low || a.name.to_lowercase() == low);
        let name = app.map_or_else(|| class.to_owned(), |a| a.icon.clone());
        self.icon(&name)
    }

    // Reading the machine

    /// Read something again, once, however many changes there were.
    fn read(&mut self, topic: Topic) {
        if topic == Topic::Battery {
            self.battery = system::battery();
            self.show_battery();
            return;
        }
        if !self.busy.insert(topic) {
            self.again.insert(topic);
            return;
        }
        let full = !self.view.is_empty();
        self.to.job(move || match topic {
            Topic::Sound => Message::Sound(system::sound()),
            Topic::Wifi if full => Message::Wifi(system::wifi(true)),
            Topic::Wifi => Message::Wifi(system::wifi(false)),
            Topic::Bluetooth => {
                let (on, devices) = system::bluetooth();
                Message::Bluetooth(on, devices)
            }
            _ => Message::Media(system::media()),
        });
    }

    fn done(&mut self, topic: Topic) {
        self.busy.remove(&topic);
        if self.again.remove(&topic) {
            self.read(topic);
        }
    }

    fn show_battery(&self) {
        let text = self.battery.as_ref().map(|b| {
            let ac = if b.plugged { " AC" } else { "" };
            format!("{:.0}%{ac}", b.percent)
        });
        self.bar.set_battery(text.unwrap_or_default().into());
        let low = |b: &system::Battery| b.percent <= 15.0 && !b.plugged;
        self.bar.set_low(self.battery.as_ref().is_some_and(low));
    }

    fn minute(&mut self, host: &mut HostOf) {
        let now = Local::now();
        self.bar.set_clock(now.format("%H:%M").to_string().into());
        self.bar
            .set_date(now.format("%a %-d %b").to_string().into());
        self.sunset();
        let left =
            60_000 - u64::from(now.second()) * 1000 - u64::from(now.timestamp_subsec_millis());
        host.later(
            Duration::from_millis(left + 20),
            Message::Tick(Tick::Minute),
        );
    }

    fn vitals(&mut self, host: &mut HostOf) {
        self.sample();
        host.later(Duration::from_secs(10), Message::Tick(Tick::Vitals));
    }

    fn sample(&mut self) {
        self.load.sample();
        let l = &self.load;
        let push = |to: &mut Vec<f32>, value: f64| {
            to.remove(0);
            to.push(value as f32);
        };
        push(&mut self.history.0, l.busy / 100.0);
        push(&mut self.history.1, l.down + l.up);
        let part = 100.0 * l.memory.0 / l.memory.1.max(0.1);
        let memory = match part {
            90.0.. => "Full".into(),
            75.0.. => "Busy".into(),
            part => format!("{part:.0}%"),
        };
        let text = format!("{:.0}%  RAM {memory}", l.busy);
        self.bar.set_vitals(text.into());
    }

    // The panel

    fn width(&self) -> u32 {
        match self.view.as_str() {
            "control" | "media" => 380,
            "wifi" => 360,
            "bt" => 340,
            "system" => 400,
            "clock" => 660,
            "find" => 620,
            "live" => 320,
            "peek" => 280,
            "desk" => desks::WIDTH,
            "scenes" => 760,
            "paper" | "share" => 720,
            "hold" => 380,
            "auto" | "log" => 600,
            "build" => 640,
            _ => 520,
        }
    }

    fn open(&mut self, host: &mut HostOf, view: &str, anchor: Option<f32>) {
        if self.view == view {
            return self.close(host);
        }
        // That one never takes the keyboard, so another cannot take its place.
        // And one that waits for an answer has to be told that there is none.
        if ["peek", "share"].contains(&self.view.as_str()) {
            self.close(host);
        }
        let known = [
            "control", "wifi", "bt", "system", "media", "clock", "find", "clip", "pad", "live",
            "scenes", "paper", "hold", "auto", "log", "build", "peek", "share", "notes", "desk",
        ];
        if !known.contains(&view) {
            tracing::warn!("there is no panel called {view}");
            return;
        }
        if view == "desk" && self.desks_item().is_none() {
            return;
        }
        if self.view == "desk" {
            self.give_back();
        }
        // Or the next new note would take the place of the one it was about.
        if view != "pad" {
            self.changing = None;
        }
        if view == "notes" {
            match keep::notes() {
                Ok(notes) => (self.kept, self.kept_trouble) = (notes, String::new()),
                Err(why) => self.kept_trouble = format!("{why:#}"),
            }
        }
        self.view = view.to_owned();
        self.open_on = active_screen(&self.state);
        // Opened by a key: rise from where its part of the bar is.
        self.anchor = anchor.unwrap_or(match view {
            "control" | "wifi" | "bt" | "system" => self.bar_length(host) as f32,
            "hold" => 180.0,
            "auto" | "log" | "build" => self.bar_length(host) as f32 - 420.0,
            // High enough to have room for what is in it.
            "find" | "clip" | "pad" | "notes" | "paper" if self.upright() => {
                host.height as f32 / 5.0
            }
            _ => self.bar_length(host) as f32 / 2.0,
        });
        self.armed.clear();
        self.selected = 0;
        match view {
            "desk" => {
                let name = std::mem::take(&mut self.watched.wanted);
                self.watch_desk(&name);
            }
            "find" => {
                self.query.clear();
                self.files = Default::default();
                self.web = Default::default();
                self.to.job(|| Message::Apps(find::apps()));
            }
            "clip" => {
                self.query.clear();
                self.clip_filter = "All";
                self.clips = keep::clips();
            }
            "pad" => {
                let old = self.changing.clone().unwrap_or_default();
                (self.note, self.note_kind) = (old.body, old.kind);
                self.timeless = false;
                self.panel.set_pad_text(self.note.as_str().into());
            }
            "notes" => {
                self.query.clear();
                self.kept_filter = "Open";
                self.doomed.clear();
            }
            "wifi" => {
                self.asking.clear();
                self.trouble.clear();
                self.read(Topic::Wifi);
            }
            "bt" => self.read(Topic::Bluetooth),
            "control" => self.to.job(|| Message::Brightness(system::brightness())),
            "media" => self.read(Topic::Media),
            "system" => self.sample(),
            "paper" => self.open_papers(),
            "auto" | "build" => self.open_automations(),
            "log" => {
                self.open_automations();
                self.read_past();
            }
            "scenes" => {
                self.scenes = scenes::load();
                self.scene_trouble.clear();
            }
            _ => {}
        }
        // Away first, so that a text field on it starts empty and focused.
        self.panel.set_view("".into());
        let bar = if self.upright() {
            0
        } else {
            self.bar_depth() as i32
        };
        let room = (host.height - 20 - bar).max(200) as f32;
        // There can be very many pictures, and the desktop should stay in view.
        let part = if ["paper", "share"].contains(&view) {
            0.72
        } else {
            1.0
        };
        self.panel.set_most(room * part);
        self.fill();
        if view == "peek" {
            let screen = (host.width as f32, host.height as f32);
            self.fill_peek(screen);
        }
        self.panel.set_view(view.into());
        let open = match view {
            "live" => format!("live:{}", self.live),
            "desk" => "live:desks".to_owned(),
            _ => view.to_owned(),
        };
        self.bar.set_open(open.into());
        self.fit(host);
        self.tick(host);
        if view == "desk" {
            let name = self.watched_desk();
            self.drop_desk_notice(host, &name);
        }
    }

    fn close(&mut self, host: &mut HostOf) {
        match self.view.as_str() {
            "paper" => self.close_papers(),
            "share" => self.end_share(),
            "desk" => {
                self.give_back();
                self.panel.set_desk_picture(Image::default());
            }
            "pad" => self.changing = None,
            _ => {}
        }
        self.view.clear();
        self.panel.set_view("".into());
        self.bar.set_open("".into());
        host.close(PANEL);
        self.place_toast(host);
    }

    /// Size the panel to what is in it, below what it rises from.
    fn fit(&mut self, host: &mut HostOf) {
        if self.view.is_empty() {
            return;
        }
        let w = self.width();
        widen(&self.panel_window, w);
        // Slint only builds new parts when it draws or shows a window, and
        // until then they have no height to measure.
        let _ = self.panel.show();
        let h = (self.panel.get_tall().ceil() as u32).max(40);
        let whole = self.bar_length(host);
        // Beside the bar its top stays where it is while it grows.
        let (long, before) = match self.upright() {
            true => (h as i32, 28),
            false => (w as i32, w as i32 / 2),
        };
        let from = self.anchor as i32 - before;
        let place = if from > whole - long - 36 {
            Place::End
        } else if from < 36 {
            Place::Along(0)
        } else {
            Place::Along(from)
        };
        self.panel_at = match place {
            Place::Along(from) => (from, long),
            _ => (whole - long, long),
        };
        if host.is_open(PANEL) {
            host.arrange(PANEL, place, (w, h));
        } else if let Err(error) = host.open(
            PANEL,
            &self.panel_window,
            place,
            (w, h),
            self.view != "peek",
        ) {
            tracing::warn!("{error}");
        }
        self.place_toast(host);
    }

    fn refresh(&mut self, host: &mut HostOf) {
        self.fill();
        if self.view == "peek" {
            self.fill_peek((host.width as f32, host.height as f32));
        }
        self.fit(host);
    }

    /// Give the open view its contents.
    fn fill(&mut self) {
        match self.view.as_str() {
            "control" => self.fill_control(),
            "wifi" => self.fill_wifi(),
            "bt" => self.fill_bt(),
            "system" => self.fill_system(),
            "media" => self.fill_media(),
            "clock" => self.fill_clock(),
            "find" => self.fill_find(),
            "clip" => self.fill_clips(),
            "pad" => self.fill_pad(),
            "notes" => self.fill_notes(),
            "live" => self.fill_live(),
            "scenes" => self.fill_scenes(),
            "paper" => self.fill_papers(),
            "share" => self.fill_share(),
            "desk" => self.fill_desk(),
            "hold" => self.fill_held(),
            "auto" | "log" | "build" => self.fill_auto(),
            _ => {}
        }
    }

    fn fill_control(&mut self) {
        let network = self.wifi.networks.iter().find(|n| n.active);
        let connected = self.bt.1.iter().filter(|d| d.connected).count();
        let tile = |id: &str, icon: &str, title: &str, on: bool, note: String| Item {
            note: note.into(),
            on,
            ..item(id, icon, title)
        };
        let state = |on: bool| if on { "On" } else { "Off" }.to_owned();
        let mut quick = vec![
            tile(
                "wifi",
                if self.wifi.on { "wifi" } else { "nowifi" },
                "Wi-Fi",
                self.wifi.on,
                network.map_or_else(|| state(self.wifi.on), |n| n.name.clone()),
            ),
            tile(
                "bt",
                "bt",
                "Bluetooth",
                self.bt.0,
                if connected > 0 {
                    format!("{connected} connected")
                } else {
                    state(self.bt.0)
                },
            ),
            tile(
                "dnd",
                "moon",
                "Do not disturb",
                self.quiet,
                state(self.quiet),
            ),
            tile(
                "autohide",
                "screen",
                "Hide the bar",
                self.look["bar_autohide"] == true,
                state(self.look["bar_autohide"] == true),
            ),
        ];
        if self.state["turns"] == true {
            let on = self.look["turn_screen"] == true;
            quick.push(tile("turn", "undo", "Turn the screen", on, state(on)));
        }
        self.panel.set_quick(renew(self.panel.get_quick(), quick));
        self.panel.set_volume(self.sound.volume);
        self.panel.set_muted(self.sound.muted);
        let sinks = self.sound.sinks.iter().map(|(name, title, on)| Item {
            on: *on,
            end: if *on { "In use".into() } else { "".into() },
            ..item(format!("sink:{name}"), "vol", title)
        });
        self.panel
            .set_sinks(renew(self.panel.get_sinks(), sinks.collect()));
        let power = [
            ("lock", "Lock"),
            ("suspend", "Suspend"),
            ("reboot", "Restart"),
            ("poweroff", "Shut down"),
        ];
        let power = power.map(|(id, title)| {
            let armed = self.armed == id;
            Item {
                on: armed,
                ..item(
                    format!("power:{id}"),
                    "",
                    if armed { "Sure?" } else { title },
                )
            }
        });
        self.panel
            .set_power(renew(self.panel.get_power(), power.to_vec()));
    }

    fn fill_wifi(&mut self) {
        let active = self.wifi.networks.iter().find(|n| n.active);
        self.panel.set_wifi_on(self.wifi.on);
        self.panel
            .set_wifi_name(active.map(|n| n.name.as_str()).unwrap_or("").into());
        self.panel
            .set_wifi_address(self.wifi.address.as_str().into());
        self.panel.set_wifi_asking(self.asking.as_str().into());
        self.panel.set_wifi_trouble(self.trouble.as_str().into());
        let networks = self.wifi.networks.iter().take(8).map(|n| {
            let kind = match (n.saved, n.secured) {
                (true, _) => "Saved",
                (_, true) => "Secured",
                _ => "Open",
            };
            Item {
                on: n.active,
                note: format!("{kind}, {}%", n.signal).into(),
                end: if n.active {
                    "Connected".into()
                } else {
                    "".into()
                },
                ..item(format!("net:{}", n.name), "wifi", &n.name)
            }
        });
        self.panel
            .set_networks(renew(self.panel.get_networks(), networks.collect()));
    }

    fn fill_bt(&mut self) {
        self.panel.set_bt_on(self.bt.0);
        let devices = self.bt.1.iter().take(10).map(|d| Item {
            on: d.connected,
            note: d
                .battery
                .as_ref()
                .map_or_else(
                    || if d.connected { "Connected" } else { "Paired" }.to_owned(),
                    |b| format!("Battery {b}%"),
                )
                .into(),
            end: if d.connected { "Disconnect" } else { "Connect" }.into(),
            ..item(format!("dev:{}", d.address), "bt", &d.name)
        });
        self.panel
            .set_devices(renew(self.panel.get_devices(), devices.collect()));
    }

    fn fill_system(&mut self) {
        let l = &self.load;
        let power = self.battery.as_ref().map(|b| match b.hours {
            Some(h) => format!(
                "{:.0}% left, about {}h {}m, {:.1} W",
                b.percent,
                h as u32,
                (h.fract() * 60.0) as u32,
                b.watts
            ),
            None if b.plugged => format!("{:.0}%, plugged in", b.percent),
            None => format!("{:.0}% left", b.percent),
        });
        self.panel.set_power_text(power.unwrap_or_default().into());
        self.panel.set_cpu(format!("{:.0}%", l.busy).into());
        self.panel.set_cpu_history(list(self.history.0.clone()));
        let net = format!("{:.1} down, {:.1} up MB/s", l.down, l.up);
        self.panel.set_net(net.into());
        // Scaled to the busiest moment on show.
        let most = self.history.1.iter().copied().fold(0.1, f32::max);
        let net = self.history.1.iter().map(|v| v / most).collect();
        self.panel.set_net_history(list(net));
        let (used, total) = l.memory;
        self.panel
            .set_memory(format!("{used:.1} of {total:.1} GiB").into());
        self.panel.set_memory_used((used / total.max(0.1)) as f32);
    }

    fn position(&self) -> f64 {
        self.media.as_ref().map_or(0.0, |m| {
            let since = if m.playing {
                self.media_at.elapsed().as_secs_f64()
            } else {
                0.0
            };
            (m.position + since).min(m.length.max(m.position))
        })
    }

    fn fill_media(&mut self) {
        let Some(m) = &self.media else {
            self.panel.set_media_title("Nothing is playing".into());
            self.panel.set_media_artist("".into());
            self.panel.set_media_position(-1.0);
            return;
        };
        let at = self.position();
        self.panel.set_media_title(m.title.as_str().into());
        self.panel.set_media_artist(m.artist.as_str().into());
        self.panel.set_media_playing(m.playing);
        self.panel.set_media_position(if m.length > 0.0 {
            (at / m.length * 100.0) as f32
        } else {
            -1.0
        });
        let text = format!("{} of {}", clock(at as u64), clock(m.length as u64));
        self.panel.set_media_elapsed(text.into());
    }

    fn fill_clock(&mut self) {
        let notes = self.notices.iter().take(12).map(Self::note_of);
        self.panel
            .set_notes(renew(self.panel.get_notes(), notes.collect()));
        self.panel.set_quiet(self.quiet);
        let today = Local::now().date_naive();
        self.panel
            .set_month(today.format("%B %Y").to_string().into());
        let day = |text: String, today: bool| Day {
            text: text.into(),
            today,
        };
        let mut days: Vec<Day> = ["M", "T", "W", "T", "F", "S", "S"]
            .map(|d| day(d.into(), false))
            .to_vec();
        let first = today.with_day(1).unwrap_or(today);
        let blank = first.weekday().num_days_from_monday() as usize;
        days.extend(std::iter::repeat_n(day(String::new(), false), blank));
        for (i, date) in first
            .iter_days()
            .take_while(|d| d.month() == first.month())
            .enumerate()
        {
            days.push(day((i + 1).to_string(), date == today));
        }
        while !days.len().is_multiple_of(7) {
            days.push(day(String::new(), false));
        }
        self.panel.set_days(list(days));
    }

    fn note_of(n: &Notice) -> Note {
        let labels = n.actions.iter().filter(|(key, _)| key != "default");
        Note {
            id: n.id.to_string().into(),
            app: n.app.as_str().into(),
            title: n.title.as_str().into(),
            body: n.body.as_str().into(),
            at: n.at.as_str().into(),
            urgent: n.urgent,
            openable: n.actions.iter().any(|(key, _)| key == "default"),
            acts: list(labels.map(|(_, label)| label.as_str().into()).collect()),
        }
    }

    fn fill_find(&mut self) {
        let names: Vec<String> = self.scenes.iter().map(|s| s.name.clone()).collect();
        let mut groups = find::search(&self.query, &self.apps, &names, &self.state);
        for (name, (query, hits)) in [("Web", &self.web), ("Files", &self.files)] {
            if hits.is_empty() || query != self.query.trim() {
                continue;
            }
            let after = groups
                .iter()
                .position(|(name, _)| name == "Commands")
                .unwrap_or(groups.len());
            groups.insert(after, (name.into(), hits.clone()));
        }
        self.hits = groups.iter().flat_map(|(_, hits)| hits.clone()).collect();
        self.selected = self.selected.min(self.hits.len().saturating_sub(1));
        let mut n = 0;
        let mut shown = Vec::new();
        for (title, hits) in groups {
            let mut items = Vec::new();
            for hit in hits {
                let chosen = n == self.selected;
                n += 1;
                items.push(Item {
                    id: hit.act.as_str().into(),
                    icon: hit.icon.as_str().into(),
                    picture: self.icon(&hit.picture),
                    title: hit.title.into(),
                    note: hit.note.into(),
                    end: if chosen { hit.end } else { String::new() }.into(),
                    on: chosen,
                });
            }
            shown.push(Group {
                title: title.into(),
                items: list(items),
            });
        }
        self.panel.set_query(self.query.as_str().into());
        self.panel.set_groups(list(shown));
    }

    fn clips_shown(&self) -> Vec<keep::Clip> {
        let query = self.query.to_lowercase();
        let wanted = |c: &&keep::Clip| {
            let kind = match self.clip_filter {
                "Text" => c.image.is_none(),
                "Images" => c.image.is_some(),
                _ => true,
            };
            kind && (query.is_empty() || c.text.to_lowercase().contains(&query))
        };
        self.clips.iter().filter(wanted).cloned().collect()
    }

    fn fill_clips(&mut self) {
        let clips = self.clips_shown();
        self.selected = self.selected.min(clips.len().saturating_sub(1));
        let from = self.selected.saturating_sub(7);
        let mut items = Vec::new();
        for (i, clip) in clips.iter().enumerate().skip(from).take(8) {
            let line = clip.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let thumb = clip.image.as_ref().map(|path| {
                let key = path.display().to_string();
                let load = || picture(path, 48).unwrap_or_default();
                self.icons.entry(key).or_insert_with(load).clone()
            });
            let pinned = if clip.pinned { ", pinned" } else { "" };
            items.push(Item {
                on: i == self.selected,
                note: format!("{}{pinned}", keep::age(clip.age)).into(),
                end: if i == self.selected { "Copy" } else { "" }.into(),
                picture: thumb.unwrap_or_default(),
                ..item(
                    format!("clip:{}", clip.id),
                    if line.starts_with("http") {
                        "globe"
                    } else {
                        "note"
                    },
                    &if clip.image.is_some() {
                        "Image".into()
                    } else {
                        short(&line, 90)
                    },
                )
            });
        }
        self.panel.set_clips(renew(self.panel.get_clips(), items));
        let filters = ["All", "Text", "Images"].map(|f| Item {
            on: f == self.clip_filter,
            ..item(format!("clip-filter:{f}"), "", f)
        });
        self.panel
            .set_clip_filters(renew(self.panel.get_clip_filters(), filters.to_vec()));
    }

    fn fill_pad(&mut self) {
        let empty = self.note.trim().is_empty();
        let old = self.changing.as_ref();
        let mut note = if empty || old.is_some_and(|o| o.body == self.note.trim()) {
            keep::Note::default()
        } else {
            keep::read_note(&self.note)
        };
        if let Some(old) = old {
            note.time = note.time.or(old.time).filter(|_| !self.timeless);
        }
        self.panel.set_pad_changes(old.is_some());
        self.panel
            .set_pad_timed(old.is_some() && note.time.is_some());
        let kind = if self.note_kind.is_empty() {
            &note.kind
        } else {
            &self.note_kind
        };
        let kinds = [
            ("todo", "check", "To do"),
            ("reminder", "bell", "Reminder"),
            ("idea", "sun", "Idea"),
            ("note", "note", "Note"),
            ("question", "search", "Question"),
        ];
        let kinds = kinds.map(|(id, icon, title)| Item {
            on: !empty && id == kind,
            ..item(format!("kind:{id}"), icon, title)
        });
        self.panel
            .set_kinds(renew(self.panel.get_kinds(), kinds.to_vec()));
        let hint = match note.time {
            _ if empty => "The type is worked out as you write.".into(),
            Some(t) => format!("Will remind you {}", t.format("%A %-d %B at %H:%M")),
            None => "Press Enter to save".into(),
        };
        self.panel.set_pad_hint(hint.into());
    }

    fn notes_shown(&self) -> Vec<&keep::Kept> {
        keep::chosen(&self.kept, self.kept_filter, &self.query)
    }

    fn fill_notes(&mut self) {
        const ROWS: usize = 9;
        let shown = self.notes_shown();
        let selected = self.selected.min(shown.len().saturating_sub(1));
        let from = selected / ROWS * ROWS;
        let now = Local::now();
        let rows = shown
            .iter()
            .enumerate()
            .skip(from)
            .take(ROWS)
            .map(|(i, n)| {
                let kind = match n.kind.as_str() {
                    "todo" => "To do",
                    other => other,
                };
                let mut said = crate::hints::capital(kind);
                if let Some(time) = n.time.filter(|_| !n.done) {
                    let late = if time < now { ", was due" } else { "," };
                    said += &format!("{late} {}", keep::day(time, now));
                }
                if n.repeats {
                    said += ", repeats";
                }
                Item {
                    on: i == selected,
                    note: said.into(),
                    end: if n.id == self.doomed { "Sure?" } else { "" }.into(),
                    ..item(
                        n.id.clone(),
                        if n.done { "check" } else { "" },
                        &short(&n.body, 90),
                    )
                }
            });
        let rows = rows.collect();
        let count = shown.len();
        let hint = if !self.kept_trouble.is_empty() {
            self.kept_trouble.clone()
        } else if count > ROWS {
            format!("{} to {} of {count}", from + 1, (from + ROWS).min(count))
        } else {
            String::new()
        };
        self.selected = selected;
        self.panel.set_kept(renew(self.panel.get_kept(), rows));
        self.panel.set_kept_hint(hint.into());
        self.panel.set_kept_pages(count > ROWS);
        let filters = ["Open", "Upcoming", "Done"].map(|f| Item {
            on: f == self.kept_filter,
            ..item(format!("notes-filter:{f}"), "", f)
        });
        self.panel
            .set_kept_filters(renew(self.panel.get_kept_filters(), filters.to_vec()));
    }

    /// Do something to a kept note, and show what came of it.
    fn with_kept(&mut self, host: &mut HostOf, what: &str, id: &str) {
        let Some(note) = self.kept.iter().find(|n| n.id == id).cloned() else {
            return;
        };
        let doomed = std::mem::take(&mut self.doomed);
        let done = match what {
            "notes-open" => {
                self.changing = Some(note);
                return self.open(host, "pad", Some(self.anchor));
            }
            "notes-done" => keep::finish(id, !note.done),
            _ if doomed == id => keep::remove(id),
            _ => {
                self.doomed = id.to_owned();
                return self.refresh(host);
            }
        };
        self.kept_trouble = match done {
            Ok(()) => String::new(),
            Err(why) => format!("{why:#}"),
        };
        if let Ok(notes) = keep::notes() {
            self.kept = notes;
        }
        self.refresh(host);
    }

    fn fill_scenes(&mut self) {
        let mut cards = Vec::new();
        for scene in self.scenes.clone() {
            let tiles = scenes::tiles(&scene.layout);
            let tiles = tiles.into_iter().map(|(slot, r)| SceneTile {
                x: r.x as f32,
                y: r.y as f32,
                w: r.w as f32,
                h: r.h as f32,
                icon: scene
                    .windows
                    .get(slot)
                    .map(|w| self.icon_of(&w.app))
                    .unwrap_or_default(),
            });
            cards.push(SceneCard {
                name: scene.name.as_str().into(),
                tiles: list(tiles.collect()),
            });
        }
        self.panel.set_scenes(renew(self.panel.get_scenes(), cards));
        let spaces = self.state["workspaces"].as_array();
        let here = spaces.and_then(|s| s.iter().find(|s| s["active"] == true));
        let some = here.is_some_and(|s| s["windows"].as_array().is_some_and(|w| !w.is_empty()));
        self.panel.set_scene_can_save(some);
        self.panel
            .set_scene_trouble(self.scene_trouble.as_str().into());
    }

    fn save_scene(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let asked = knead::ask(&json!({ "request": "save_scene" }));
        let saved = asked.and_then(|scene| {
            let mut scene: Scene = serde_json::from_value(scene.unwrap_or_default())?;
            scene.name = short(name, 40);
            self.scenes.retain(|s| s.name != scene.name);
            self.scenes.push(scene);
            scenes::store(&self.scenes)
        });
        self.scene_trouble = match saved {
            Ok(()) => String::new(),
            Err(error) => format!("Not saved: {error}"),
        };
    }

    fn open_scene(&mut self, host: &mut HostOf, name: &str) {
        self.close(host);
        self.scenes = scenes::load();
        let scene = self
            .scenes
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name));
        let asked = match scene {
            Some(scene) => knead::ask(&json!({ "request": "restore_scene", "scene": scene })),
            None => Err(anyhow::anyhow!("there is no scene called {name}")),
        };
        if let Err(error) = asked {
            tracing::warn!("scene: {error}");
        }
    }

    /// Every shortcut, in columns of about the same height.
    fn show_hints(&mut self, host: &mut HostOf) {
        let binds = knead::ask(&json!({ "request": "binds" }));
        let binds = binds.ok().flatten().unwrap_or_default();
        let mut groups: Vec<(String, Vec<Item>)> = Vec::new();
        // In a window, Alt takes the place of Super.
        let has_super = |b: &Value| b["keys"][0] == "Super";
        let all = || binds.as_array().into_iter().flatten();
        let held = if all().any(has_super) { "Super" } else { "Alt" };
        let mut seen = std::collections::HashSet::new();
        for bind in all() {
            // Only the first with the same keys is ever used.
            if !seen.insert(bind["keys"].to_string()) {
                continue;
            }
            let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
            let (mut label, category) = (text(&bind["label"]), text(&bind["category"]));
            let mut keys: Vec<String> = bind["keys"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            let key = keys.pop().unwrap_or_default();
            // One line is enough for all the workspaces, and for the arrows.
            let digit = key.len() == 1 && key.starts_with(|c: char| c.is_ascii_digit());
            let arrow = ["left", "right", "up", "down"].contains(&key.to_lowercase().as_str());
            if (digit && key != "1")
                || (arrow && !key.eq_ignore_ascii_case("left"))
                || label.contains("vim")
                || key.len() == 1 && "hjkl".contains(&key)
            {
                continue;
            }
            // Super is already down, so it goes without saying.
            if keys.first().is_some_and(|k| k == held) {
                keys.remove(0);
            }
            keys.push(if digit {
                label = label
                    .trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ')
                    .to_owned();
                "1 to 9".into()
            } else if arrow {
                label = label.trim_end_matches(" left").to_owned();
                "Arrows".into()
            } else {
                scenes::key_name(&key)
            });
            let line = Item {
                end: keys.join(" ").into(),
                ..item("", "", &crate::hints::say(&label))
            };
            match groups.iter_mut().find(|(name, _)| *name == category) {
                Some((_, items)) => items.push(line),
                None => groups.push((category, vec![line])),
            }
        }
        groups.retain(|(name, _)| name != "media");
        groups.sort_by_key(|(_, items)| std::cmp::Reverse(items.len()));
        let mut columns: Vec<(usize, Vec<Group>)> = vec![(0, Vec::new()); 4];
        for (name, items) in groups {
            let least = columns.iter_mut().min_by_key(|(n, _)| *n);
            let (count, column) = least.expect("there are four");
            *count += items.len() + 2;
            let mut title = name;
            if let Some(first) = title.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            column.push(Group {
                title: title.into(),
                items: list(items),
            });
        }
        let columns = columns.into_iter().map(|(_, groups)| Sheet {
            groups: list(groups),
        });
        self.hints.set_columns(list(columns.collect()));
        let w = (host.width - 40).clamp(400, 1180) as u32;
        widen(&self.hints_window, w);
        let _ = self.hints.show();
        let h = (self.hints.get_tall().ceil() as u32).clamp(40, host.height.max(200) as u32 - 60);
        if !host.is_open(HINTS)
            && let Err(error) = host.open(HINTS, &self.hints_window, Place::Bottom, (w, h), false)
        {
            tracing::warn!("{error}");
        }
    }

    fn fill_live(&mut self) {
        match self.live.as_str() {
            "rec" => return self.fill_recording(),
            "share" => return self.fill_sharing(),
            "build" => return self.fill_build(),
            "web" => return self.fill_downloads(),
            _ => {}
        }
        let Some(t) = &self.timer else { return };
        let left = t.left();
        self.panel.set_live_what(
            if t.paused.is_some() {
                "Paused"
            } else {
                "Timer"
            }
            .into(),
        );
        self.panel
            .set_live_big(clock(left.as_secs_f64().ceil() as u64).into());
        self.panel
            .set_live_part((left.as_secs_f64() / t.total.as_secs_f64()) as f32);
        let pause = if t.paused.is_some() {
            "Resume"
        } else {
            "Pause"
        };
        self.panel.set_live_buttons(renew(
            self.panel.get_live_buttons(),
            vec![
                Item {
                    on: true,
                    ..item("timer-pause", "", pause)
                },
                item("timer-more", "", "Add a minute"),
                item("timer-stop", "", "Stop"),
            ],
        ));
    }

    // Things that count

    fn needs_ticks(&self) -> Option<Duration> {
        let running = self.timer.as_ref().is_some_and(|t| t.paused.is_none());
        let playing = self.view == "media" && self.media.as_ref().is_some_and(|m| m.playing);
        let busy = self.recording.is_some() || self.build.is_some();
        if running || playing || busy {
            Some(Duration::from_secs(1))
        } else {
            (self.view == "system").then_some(Duration::from_secs(2))
        }
    }

    fn tick(&mut self, host: &mut HostOf) {
        self.show_live();
        if let Some(wait) = self.needs_ticks()
            && !self.ticking
        {
            self.ticking = true;
            host.later(wait, Message::Tick(Tick::Second));
        }
    }

    fn show_live(&self) {
        let live = self.timer.as_ref().map(|t| {
            let left = clock(t.left().as_secs_f64().ceil() as u64);
            item(
                "timer",
                if t.paused.is_some() { "pause" } else { "bell" },
                &left,
            )
        });
        let live = self.build_item().into_iter().chain(live);
        let live = live.chain(self.recording_item());
        let live = live.chain(self.downloads_item());
        let live = live.chain(self.sharing_item());
        let live = live.chain(self.desks_item());
        self.bar.set_live(list(live.collect()));
    }

    fn second(&mut self, host: &mut HostOf) {
        self.ticking = false;
        self.check_recording(host);
        if self.view == "system" {
            self.sample();
            self.battery = system::battery();
            self.show_battery();
        }
        if self.timer.as_ref().is_some_and(|t| t.left().is_zero()) {
            self.timer = None;
            if self.view == "live" && self.live == "timer" {
                self.close(host);
            }
            self.say(
                host,
                Notice {
                    app: "Timer".into(),
                    title: "Time is up".into(),
                    urgent: true,
                    sound: Some("timer"),
                    actions: vec![("minute".into(), "Add a minute".into())],
                    ..Notice::default()
                },
            );
        }
        self.refresh(host);
        self.tick(host);
    }

    fn start_timer(&mut self, host: &mut HostOf, seconds: u64) {
        let total = Duration::from_secs(seconds.max(1));
        self.timer = Some(Timer {
            end: Instant::now() + total,
            total,
            paused: None,
        });
        self.tick(host);
    }

    /// Show the volume or brightness where the clock usually is.
    fn level(&mut self, host: &mut HostOf, icon: &str, part: f32, text: String) {
        self.bar.set_level_icon(icon.into());
        self.bar.set_level(part);
        self.bar.set_level_text(text.into());
        self.bar.set_leveling(true);
        host.cancel(self.level_end.take());
        self.level_end = host.later(Duration::from_millis(1600), Message::Tick(Tick::Level));
    }

    // Notifications

    /// A notification from the shell itself.
    fn say(&mut self, host: &mut HostOf, mut notice: Notice) {
        self.next = self.next.checked_add(1).unwrap_or(OURS);
        notice.id = self.next;
        notice.at = Local::now().format("%H:%M").to_string();
        notice.timeout = -1;
        self.notice(host, notice);
    }

    /// Play the sound for something that happened, if there is a sound theme.
    fn sound_of(&mut self, what: &str) {
        let theme = self.look["sound_theme"].as_str().unwrap_or("");
        let long = |t: Instant| t.elapsed() > Duration::from_millis(120);
        if what.is_empty() || theme.is_empty() || !self.sounded.is_none_or(long) {
            return;
        }
        let chosen = self.look["sounds"][what].as_str();
        let name = chosen.unwrap_or(match what {
            "urgent" => "dialog-warning",
            "timer" => "alarm-clock-elapsed",
            "shot" => "screen-capture",
            "volume" => "audio-volume-change",
            _ => "message-new-instant",
        });
        if let Some(file) = find::sound_file(theme, name) {
            let volume = self.look["sound_volume"].as_f64().unwrap_or(1.0);
            self.sounded = Some(Instant::now());
            launch(&[
                "pw-play",
                "--volume",
                &volume.to_string(),
                &file.to_string_lossy(),
            ]);
        }
    }

    fn notice(&mut self, host: &mut HostOf, notice: Notice) {
        // One that is only brought up to date has been heard already.
        let known = |n: &Notice| n.id == notice.id;
        let heard = self.notices.iter().chain(&self.showing).any(known);
        if !heard && (!self.quiet || notice.urgent) {
            self.sound_of(match notice.sound {
                Some(sound) => sound,
                None if notice.urgent => "urgent",
                None => "notice",
            });
        }
        self.notices.retain(|n| n.id != notice.id);
        if !notice.passing {
            self.notices.insert(0, notice.clone());
            self.notices.truncate(HISTORY);
        }
        if !self.quiet || notice.urgent {
            self.toast.set_note(Self::note_of(&notice));
            host.cancel(self.toast_end.take());
            let wait = match notice.timeout {
                _ if notice.urgent => None,
                0 => None,
                t if t > 0 => Some((t as u64).clamp(1500, 30_000)),
                _ => Some(5000),
            };
            self.toast_end = wait
                .and_then(|ms| host.later(Duration::from_millis(ms), Message::Tick(Tick::Toast)));
            self.showing = Some(notice);
            self.place_toast(host);
        }
        self.count();
        if self.view == "clock" {
            self.refresh(host);
        }
    }

    fn count(&self) {
        self.bar.set_count(self.notices.len() as i32);
        self.bar.set_quiet(self.quiet);
    }

    /// At the end of the bar, or beside the panel if that is there.
    fn place_toast(&mut self, host: &mut HostOf) {
        // A notification passes, and then the reminder is there again.
        let due = self.due.first().filter(|_| self.showing.is_none());
        if self.showing.is_none() && due.is_none() {
            return host.close(TOAST);
        }
        self.toast.set_reminds(due.is_some());
        if let Some(due) = due {
            let more = match self.due.len() {
                1 => String::new(),
                n => format!(", {} more", n - 1),
            };
            let when = keep::day(due.at, Local::now());
            self.toast
                .set_due_when(format!("Reminder, {when}{more}").into());
            self.toast.set_due_text(due.body.as_str().into());
            let labels = due.snooze.iter().map(|(label, _)| label.into());
            self.toast.set_due_snooze(list(labels.collect()));
        }
        widen(&self.toast_window, TOAST_WIDTH);
        let _ = self.toast.show();
        let size = (TOAST_WIDTH, (self.toast.get_tall().ceil() as u32).max(40));
        let long = if self.upright() { size.1 } else { size.0 } as i32;
        let (from, panel) = self.panel_at;
        let in_the_way = !self.view.is_empty() && from + panel > self.bar_length(host) - long - 36;
        let place = match in_the_way {
            true if from > long + 36 => Place::Along(from - long - 36),
            true => Place::Along(0),
            false => Place::End,
        };
        if host.is_open(TOAST) {
            host.arrange(TOAST, place, size);
        } else if let Err(error) = host.open(TOAST, &self.toast_window, place, size, false) {
            tracing::warn!("{error}");
        }
    }

    /// Also when notifications are off: the user asked for this one.
    fn remind(&mut self, host: &mut HostOf, due: keep::Due) {
        self.due.retain(|d| d.id != due.id);
        self.due.insert(0, due);
        self.sound_of("timer");
        self.place_toast(host);
    }

    fn answer_due(&mut self, host: &mut HostOf, what: &str) {
        if self.due.is_empty() {
            return;
        }
        let due = self.due.remove(0);
        let done = match what {
            // One that repeats has its next time already, and would lose it.
            "done" if !due.repeats => keep::finish(&due.id, true),
            "done" | "drop" => Ok(()),
            n => match n.parse().ok().and_then(|n: usize| due.snooze.get(n)) {
                Some((_, until)) => keep::snooze(&due.id, until),
                None => Ok(()),
            },
        };
        self.place_toast(host);
        if let Err(why) = done {
            let notice = Notice {
                app: "Breadpad".into(),
                title: "The reminder was not changed".into(),
                body: format!("{why:#}"),
                ..Notice::default()
            };
            self.say(host, notice);
        }
    }

    /// Ask whether to report a bread app that crashed or hangs. Nothing is sent
    /// before the user has seen the report and agreed.
    fn offer_report(&mut self, host: &mut HostOf, event: &str, app: &str) {
        let Some(name) = crate::hints::bread_app(app) else {
            return;
        };
        // One that crashes over and over asks once in a while.
        let again = Duration::from_secs(10 * 60);
        let asked = |(of, at, _): &(String, Instant, u32)| of == app && at.elapsed() < again;
        if self.asked.iter().any(asked) {
            return;
        }
        let title = match event {
            "bread.bug.freeze" => format!("{name} does not respond"),
            _ => format!("{name} crashed"),
        };
        let notice = Notice {
            app: "Problem".into(),
            title,
            body: "A report helps to fix it. You see all of it before it is sent.".into(),
            actions: vec![
                (format!("report:{app}"), "Report".into()),
                ("later".into(), "Not now".into()),
            ],
            ..Notice::default()
        };
        self.say(host, notice);
        self.asked.retain(|(of, ..)| of != app);
        self.asked.push((app.to_owned(), Instant::now(), self.next));
    }

    /// An app that hung goes on, so there is no need to ask.
    fn withdraw_report(&mut self, host: &mut HostOf, app: &str) {
        let asked = self.asked.iter().find(|(of, ..)| of == app);
        if let Some(id) = asked.map(|(.., id)| *id) {
            self.forget(host, id, 3);
        }
    }

    fn end_toast(&mut self, host: &mut HostOf) {
        self.showing = None;
        host.cancel(self.toast_end.take());
        self.place_toast(host);
    }

    fn forget(&mut self, host: &mut HostOf, id: u32, why: u32) {
        let known = self.notices.iter().any(|n| n.id == id);
        self.notices.retain(|n| n.id != id);
        let shown = self.showing.as_ref().is_some_and(|n| n.id == id);
        if shown {
            self.end_toast(host);
        }
        if (known || shown)
            && id < OURS
            && let Some(bus) = &self.bus
        {
            notices::closed(bus, id, why);
        }
        self.count();
        self.refresh(host);
    }

    fn notice_act(&mut self, host: &mut HostOf, id: u32, which: usize) {
        let all = self.notices.iter().chain(&self.showing);
        let key = all.filter(|n| n.id == id).find_map(|n| {
            let mut labels = n.actions.iter().filter(|(key, _)| key != "default");
            labels.nth(which).map(|(key, _)| key.clone())
        });
        if let Some(key) = key {
            if id >= OURS {
                match key.split_once(':') {
                    Some(("show", _)) => {
                        self.forget(host, id, 2);
                        return self.act(host, &key);
                    }
                    Some(("desk", name)) => {
                        name.clone_into(&mut self.watched.wanted);
                        self.forget(host, id, 2);
                        return self.open(host, "desk", None);
                    }
                    Some(("undo", command)) => {
                        knead::act(json!({ "action": "exec", "command": command }));
                    }
                    Some(("report", app)) => launch(&["breadbug-launch", "--app", app]),
                    Some((what, path)) => {
                        self.forget(host, id, 2);
                        return self.with_shot(host, what, Path::new(path));
                    }
                    None if key == "minute" => self.start_timer(host, 60),
                    None if key == "why" => {
                        self.forget(host, id, 2);
                        return self.open(host, "log", None);
                    }
                    None if key == "automate" || key == "never" => {
                        self.forget(host, id, 2);
                        return self.answer(host, key == "automate");
                    }
                    None => {}
                }
            } else if let Some(bus) = &self.bus {
                notices::acted(bus, id, &key);
            }
        }
        // Closed by the server after its action, not dismissed by the user.
        self.forget(host, id, 3);
    }

    /// The body of a notification was clicked: invoke its default action.
    fn notice_default(&mut self, host: &mut HostOf, id: u32) {
        let all = self.notices.iter().chain(&self.showing);
        let has = all
            .filter(|n| n.id == id)
            .find_map(|n| n.actions.iter().find(|(k, _)| k == "default").map(|_| ()));
        if has.is_none() {
            return;
        }
        if id < OURS
            && let Some(bus) = &self.bus
        {
            notices::acted(bus, id, "default");
        }
        self.forget(host, id, 3);
    }

    // Doing things

    fn choose(&mut self, host: &mut HostOf) {
        match self.view.as_str() {
            "find" => {
                if let Some(hit) = self.hits.get(self.selected) {
                    let act = hit.act.clone();
                    self.act(host, &act);
                }
            }
            "clip" => {
                if let Some(clip) = self.clips_shown().get(self.selected) {
                    self.copy_clip(host, clip);
                }
            }
            "notes" => {
                let id = self.notes_shown().get(self.selected).map(|n| n.id.clone());
                self.with_kept(host, "notes-open", &id.unwrap_or_default());
            }
            _ => {}
        }
    }

    fn copy_clip(&mut self, host: &mut HostOf, clip: &keep::Clip) {
        match &clip.image {
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => copy(Some(&clip.kind), &bytes),
                Err(error) => tracing::warn!("{}: {error}", path.display()),
            },
            None => copy(None, clip.text.as_bytes()),
        }
        self.close(host);
    }

    fn join(&mut self, name: String, password: Option<String>) {
        self.trouble = format!("Connecting to {name}");
        self.to.job(move || {
            let mut command = Command::new("timeout");
            command.args(["40", "nmcli", "--wait", "35"]);
            match &password {
                // On standard input, where other programs cannot see it.
                Some(_) => command.args(["--ask", "dev", "wifi", "connect", &name]),
                None => command.args(["dev", "wifi", "connect", &name]),
            };
            let child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            let ok = child.and_then(|mut child| {
                if let (Some(mut input), Some(p)) = (child.stdin.take(), password) {
                    writeln!(input, "{p}")?;
                }
                child.wait()
            });
            let trouble = (!ok.is_ok_and(|s| s.success()))
                .then(|| format!("Could not connect to {name}. Check the password and try again."));
            Message::Joined(name, trouble)
        });
    }

    fn power(&mut self, host: &mut HostOf, what: &str) {
        if what != "lock" && self.armed != what {
            self.armed = what.to_owned();
            host.later(Duration::from_secs(3), Message::Tick(Tick::Disarm));
            return self.refresh(host);
        }
        self.close(host);
        // Through Knead, which knows whether this is the real session.
        let command = match what {
            "lock" => "loginctl lock-session".to_owned(),
            other => format!("systemctl {other}"),
        };
        knead::act(json!({ "action": "exec", "command": command }));
    }

    fn act(&mut self, host: &mut HostOf, what: &str) {
        let (verb, rest) = what.split_once(':').unwrap_or((what, ""));
        let from_find = self.view == "find";
        match verb {
            "space" => {
                let n: u32 = rest.parse().unwrap_or(1);
                self.point_at(host, None);
                knead::act(json!({ "action": "focus", "workspace": n }));
            }
            "show" => {
                let id: u64 = rest.parse().unwrap_or(0);
                self.close(host);
                knead::act(json!({ "action": "show", "window": id }));
            }
            "exec" => {
                self.close(host);
                knead::act(json!({ "action": "exec", "command": rest }));
            }
            "breadcode" => {
                self.close(host);
                open_breadcode(rest);
            }
            "knead" => {
                self.close(host);
                knead::act(json!({ "action": rest }));
            }
            "open" => {
                let anchor = (!from_find).then_some(self.anchor);
                self.open(host, rest, anchor);
            }
            "share" => self.share_key(host, rest),
            "copy" => {
                copy(None, rest.as_bytes());
                self.close(host);
            }
            "web-pause" => {
                let request = json!({ "type": "pause", "on": rest == "on" });
                std::thread::spawn(move || find::web_open(&request));
            }
            "web" | "web-tab" => {
                let request = match rest.parse::<i64>() {
                    Ok(tab) if verb == "web-tab" => json!({ "type": "show", "tab": tab }),
                    _ => json!({ "type": "open", "url": rest }),
                };
                std::thread::spawn(move || find::web_open(&request));
                self.close(host);
            }
            "file" => {
                launch(&["xdg-open", rest]);
                self.close(host);
            }
            "space-named" => {
                self.close(host);
                knead::act(json!({ "action": "focus", "workspace": format!("name:{rest}") }));
            }
            "space-name" => {
                self.close(host);
                knead::act(json!({ "action": "name_workspace", "name": rest }));
            }
            "timer" => {
                self.close(host);
                self.start_timer(host, rest.parse().unwrap_or(60));
            }
            "scene" => {
                self.open_scene(host, rest);
                self.did_scene(host, rest);
            }
            "widget" => self.click_widget(rest),
            "scene-remove" => {
                self.scenes.retain(|s| s.name != rest);
                if let Err(error) = scenes::store(&self.scenes) {
                    self.scene_trouble = format!("Not deleted: {error}");
                }
                self.refresh(host);
            }
            "timer-pause" => {
                if let Some(t) = &mut self.timer {
                    match t.paused.take() {
                        Some(left) => t.end = Instant::now() + left,
                        None => t.paused = Some(t.left()),
                    }
                }
                self.tick(host);
                self.refresh(host);
            }
            "timer-more" => {
                let more = Duration::from_secs(60);
                if let Some(t) = &mut self.timer {
                    t.total += more;
                    t.end += more;
                    t.paused = t.paused.map(|p| p + more);
                }
                self.tick(host);
                self.refresh(host);
            }
            "timer-stop" => {
                self.timer = None;
                self.close(host);
                self.show_live();
            }
            "go" => self.choose(host),
            "focus" => self.move_focus(rest == "next"),
            "move" => {
                let count = match self.view.as_str() {
                    "clip" => self.clips_shown().len(),
                    "notes" => self.notes_shown().len(),
                    _ => self.hits.len(),
                };
                self.doomed.clear();
                if count > 0 {
                    let step = if rest == "-1" { count - 1 } else { 1 };
                    self.selected = (self.selected + step) % count;
                }
                self.refresh(host);
            }
            "clip" => {
                let id = rest.parse().unwrap_or(0);
                if let Some(clip) = self.clips.iter().find(|c| c.id == id).cloned() {
                    self.copy_clip(host, &clip);
                }
            }
            "clip-filter" => {
                self.clip_filter = match rest {
                    "Text" => "Text",
                    "Images" => "Images",
                    _ => "All",
                };
                self.selected = 0;
                self.refresh(host);
            }
            "clip-pin" | "clip-remove" => {
                if let Some(clip) = self.clips_shown().get(self.selected) {
                    let done = if verb == "clip-pin" {
                        keep::pin(clip.id, !clip.pinned)
                    } else {
                        keep::forget(clip)
                    };
                    if let Err(error) = done {
                        tracing::warn!("clipboard history: {error}");
                    }
                    self.clips = keep::clips();
                    self.refresh(host);
                }
            }
            "kind" => {
                self.note_kind = rest.to_owned();
                self.refresh(host);
            }
            "save-note" => self.save_note(host),
            "due" => self.answer_due(host, rest),
            "pad-timeless" => {
                self.timeless = !self.timeless;
                self.refresh(host);
            }
            "notes-filter" => {
                self.kept_filter = match rest {
                    "Upcoming" => "Upcoming",
                    "Done" => "Done",
                    _ => "Open",
                };
                self.selected = 0;
                self.doomed.clear();
                self.refresh(host);
            }
            "notes-page" => {
                let count = self.notes_shown().len();
                self.selected = match rest {
                    "-1" => self.selected.saturating_sub(9),
                    _ if self.selected / 9 < count.saturating_sub(1) / 9 => self.selected + 9,
                    _ => self.selected,
                };
                self.refresh(host);
            }
            "notes-open" | "notes-done" | "notes-remove" => {
                // The keys mean the one that is chosen.
                let id = match rest {
                    "" => self.notes_shown().get(self.selected).map(|n| n.id.clone()),
                    id => Some(id.to_owned()),
                };
                self.with_kept(host, verb, &id.unwrap_or_default());
            }
            "mute" => {
                if !self.sound.muted {
                    self.did_mute(host);
                }
                system::run(&["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]);
                if from_find {
                    self.close(host);
                }
            }
            "sink" => {
                system::run(&["pactl", "set-default-sink", rest]);
            }
            "wifi" => {
                let to = if self.wifi.on { "off" } else { "on" };
                system::run(&["nmcli", "radio", "wifi", to]);
                self.read(Topic::Wifi);
            }
            "net" => {
                let network = self.wifi.networks.iter().find(|n| n.name == rest);
                if let Some(n) = network.filter(|n| !n.active) {
                    if n.secured && !n.saved {
                        self.asking = rest.to_owned();
                        self.trouble.clear();
                    } else {
                        self.join(rest.to_owned(), None);
                    }
                    self.refresh(host);
                }
            }
            "bt" => {
                let to = if self.bt.0 { "off" } else { "on" };
                system::run(&["bluetoothctl", "power", to]);
                self.read(Topic::Bluetooth);
            }
            "dev" => {
                let on = self.bt.1.iter().any(|d| d.address == rest && d.connected);
                let (verb, address) = (if on { "disconnect" } else { "connect" }, rest.to_owned());
                self.to.job(move || {
                    system::run(&["bluetoothctl", verb, &address]);
                    Message::Changed(Topic::Bluetooth)
                });
            }
            "media" => {
                system::run(&["playerctl", rest]);
                self.read(Topic::Media);
            }
            "power" => self.power(host, rest),
            "shot" => self.shoot(host, rest),
            "record" => self.record(host),
            "autohide" => {
                self.hide_bar();
                if from_find {
                    self.close(host);
                }
            }
            "turn" => self.keep_turning(),
            "typing" => {
                let ask = json!({ "request": "typing", "on": rest == "1" });
                if let Err(error) = knead::ask(&ask) {
                    tracing::warn!("typing: {error}");
                }
            }
            "peek" => self.point_at(host, rest.parse().ok()),
            "paper" => self.recolour(Some(rest.into())),
            verb if verb.starts_with("hold-") => self.hold_act(host, verb, rest),
            verb if verb.starts_with("desk-") => self.desk_act(host, verb, rest),
            verb if verb.starts_with("auto-") => self.auto_act(host, verb, rest),
            "tone" => {
                self.set_tone(rest);
                if from_find {
                    self.close(host);
                }
                self.refresh(host);
            }
            verb if verb.starts_with("shot-") => self.shot_act(host, verb, rest),
            "dnd" => {
                self.quiet = !self.quiet;
                self.count();
                if from_find {
                    self.close(host);
                }
                self.refresh(host);
            }
            "clear" => {
                let ids: Vec<u32> = self.notices.iter().map(|n| n.id).collect();
                for id in ids {
                    self.forget(host, id, 2);
                }
                if from_find {
                    self.close(host);
                }
            }
            "drop" => self.forget(host, rest.parse().unwrap_or(0), 2),
            "act" => {
                let (id, which) = rest.split_once(':').unwrap_or((rest, "0"));
                self.notice_act(host, id.parse().unwrap_or(0), which.parse().unwrap_or(0));
            }
            "note-open" => self.notice_default(host, rest.parse().unwrap_or(0)),
            other => tracing::warn!("nothing is called {other}"),
        }
    }

    fn save_note(&mut self, host: &mut HostOf) {
        if self.note.trim().is_empty() {
            return;
        }
        if let Some(old) = self.changing.take() {
            let done = keep::change(&old, &self.note, &self.note_kind, self.timeless);
            self.open(host, "notes", Some(self.anchor));
            if let Err(why) = done {
                self.kept_trouble = format!("{why:#}");
                self.refresh(host);
            }
            return;
        }
        let (title, body) = match keep::save(&self.note, &self.note_kind) {
            Ok(body) => ("Saved", body),
            Err(error) => {
                tracing::warn!("note: {error:#}");
                ("The note was not saved properly", format!("{error}"))
            }
        };
        self.close(host);
        self.say(
            host,
            Notice {
                app: "Breadpad".into(),
                title: title.into(),
                body,
                passing: true,
                ..Notice::default()
            },
        );
    }

    fn edit(&mut self, host: &mut HostOf, what: &str, text: String) {
        match what {
            "find" => {
                self.query = text;
                self.selected = 0;
                if self.query.trim().len() > 2 {
                    host.later(Duration::from_millis(160), Message::Tick(Tick::Files));
                }
            }
            "clip" | "notes" => {
                self.query = text;
                self.selected = 0;
                self.doomed.clear();
            }
            "pad" => self.note = text,
            "desk-key" => return self.desk_key("", &text),
            what if what.starts_with("desk-key:") => {
                return self.desk_key(&what["desk-key:".len()..], &text);
            }
            "shot-key" => return self.shot_key(host, false, &text),
            "shot-ctrl" => return self.shot_key(host, true, &text),
            "scene-save" => self.save_scene(&text),
            "wifi-password" => {
                let name = std::mem::take(&mut self.asking);
                self.join(name, Some(text));
            }
            _ => return,
        }
        self.refresh(host);
    }

    /// The keyboard goes to the next thing in the panel, or the one before.
    fn move_focus(&self, on: bool) {
        let text: SharedString = if on { Key::Tab } else { Key::Backtab }.into();
        let window = &self.panel_window;
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn slide(&mut self, host: &mut HostOf, what: &str, value: f32) {
        match what {
            "volume" => {
                self.sound.volume = value.round();
                let level = format!("{:.2}", value / 100.0);
                system::run(&["wpctl", "set-volume", "@DEFAULT_AUDIO_SINK@", &level]);
            }
            "brightness" => {
                // Never quite dark, or there would be no way back.
                let level = format!("{:.0}%", value.max(2.0));
                system::run(&["brightnessctl", "-q", "set", &level]);
                self.panel.set_brightness(value.max(2.0));
            }
            "position" => {
                if let Some(m) = &mut self.media {
                    m.position = f64::from(value) / 100.0 * m.length;
                    self.media_at = Instant::now();
                    system::run(&["playerctl", "position", &format!("{:.1}", m.position)]);
                }
            }
            _ => {}
        }
        self.refresh(host);
    }

    fn sound(&mut self, host: &mut HostOf, sound: system::Sound) {
        let changed = (sound.volume, sound.muted) != (self.sound.volume, self.sound.muted);
        self.sound = sound;
        // Not the first time, and not while the slider shows it anyway.
        if std::mem::replace(&mut self.heard, true) && changed && self.view != "control" {
            let s = &self.sound;
            let (icon, part, text) = if s.muted {
                ("mute", 0.0, "Muted".to_owned())
            } else {
                ("vol", s.volume / 150.0, format!("{:.0}%", s.volume))
            };
            self.level(host, icon, part, text);
            if !self.sound.muted {
                self.sound_of("volume");
            }
        }
    }

    fn told(&mut self, host: &mut HostOf, event: knead_ipc::Event) {
        match event.event.as_str() {
            "state" => self.layout(host, event.data),
            "settings" => {
                self.settings(host, &event.data);
                self.asked_to_recolour();
                if ["paper", "control"].contains(&self.view.as_str()) {
                    self.refresh(host);
                }
            }
            "panel" => {
                let view = event.data["open"].as_str().unwrap_or("").to_owned();
                if view == "record" {
                    return self.record(host);
                }
                if let Some(path) = view.strip_prefix("share:") {
                    return self.asked_to_share(path.to_owned());
                }
                if let Some(what) = view.strip_prefix("shot:") {
                    return self.shoot(host, what);
                }
                match event.data["type"].as_str() {
                    // Typed in the overview, perhaps several letters at once.
                    Some(text) => {
                        if self.view != view {
                            self.open(host, &view, None);
                        }
                        let text: SharedString = text.into();
                        self.panel_window
                            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                        self.panel_window
                            .dispatch_event(WindowEvent::KeyReleased { text });
                    }
                    None => self.open(host, &view, None),
                }
            }
            "scene" => {
                let name = event.data["open"].as_str().unwrap_or("").to_owned();
                self.open_scene(host, &name);
            }
            "hints" => {
                if event.data["show"] == true {
                    self.show_hints(host);
                } else {
                    host.close(HINTS);
                }
            }
            "say" => {
                let text = |name: &str| event.data[name].as_str().unwrap_or("").to_owned();
                self.say(
                    host,
                    Notice {
                        app: "Knead".into(),
                        title: text("title"),
                        body: text("body"),
                        urgent: true,
                        ..Notice::default()
                    },
                );
            }
            "dismiss" if !self.view.is_empty() => self.close(host),
            _ => {}
        }
    }

    /// Give every screen a bar.
    fn match_screens(&mut self, host: &mut HostOf) -> Result<()> {
        let screens = host.screens();
        for (gone, _) in self
            .bars
            .extract_if(.., |(name, _)| !screens.contains(name))
        {
            host.close(&bar_on(&gone));
        }
        for screen in screens {
            if self.bars.iter().any(|(name, _)| *name == screen) {
                continue;
            }
            let (bar, window) = crate::host::component(Bar::new)?;
            host.open(
                bar_on(&screen),
                &window,
                Place::Bar,
                (0, self.bar_depth()),
                false,
            )?;
            bar.show()?;
            let clicked = self.to.clone();
            bar.global::<Showing>().on_pressed(move |what, x| {
                let _ = clicked.send(Message::Bar(what.into(), x));
            });
            wire(&bar.global::<Act>(), &self.to);
            Self::paint(&bar.global::<Theme>(), dressed(&self.look, "bar"));
            bar.set_upright(self.upright());
            self.bars.push((screen, bar));
        }
        let screens = self.state["screens"].as_array().cloned();
        for screen in screens.unwrap_or_default() {
            self.fill_spaces(&screen);
        }
        Ok(())
    }

    /// What only one screen's bar shows.
    fn fill_spaces(&mut self, screen: &Value) {
        let Some(at) = self
            .bars
            .iter()
            .position(|(n, _)| screen["name"] == n.as_str())
        else {
            return;
        };
        let spaces: Vec<Space> = shown_spaces(screen)
            .map(|s| Space {
                windows: s["windows"].as_array().map_or(0, |w| w.len() as i32),
                active: s["active"] == true,
                name: s["name"].as_str().unwrap_or("").into(),
                number: s["number"].as_i64().unwrap_or(0) as i32,
            })
            .collect();
        let active = spaces.iter().position(|s| s.active).unwrap_or(0);
        let shelf = screen["shelf"].as_array().into_iter().flatten();
        let mut items = Vec::new();
        for id in shelf.filter_map(Value::as_u64) {
            let window = self.state["windows"][id.to_string()].clone();
            let class = window["app"].as_str().unwrap_or("");
            items.push(Item {
                picture: self.icon_of(class),
                ..item(
                    id.to_string(),
                    "panel",
                    window["title"].as_str().unwrap_or(class),
                )
            });
        }
        let bar = &self.bars[at].1;
        bar.set_active(active as i32);
        bar.set_spaces(list(spaces));
        bar.set_shelf(list(items));
    }

    /// What is at one side of a bar now. An empty one would leave a gap.
    fn in_bar(&self, bar: &Bar, side: &str) -> Vec<SharedString> {
        let listed = |side: &str| self.look[side].as_array().cloned().unwrap_or_default();
        let hidden = listed("bar_hidden");
        let named = |side: &str| {
            let mut all = listed(side);
            all.retain(|name| !hidden.contains(name));
            all
        };
        let some = |name: &str| match name {
            "right_of_workspaces" => bar.get_by_spaces().row_count() > 0,
            "left_of_clock" => bar.get_before_clock().row_count() > 0,
            "right_of_clock" => bar.get_after_clock().row_count() > 0,
            "left_of_stats" => bar.get_by_stats().row_count() > 0,
            "media" => !bar.get_media().is_empty(),
            "shelf" => bar.get_shelf().row_count() > 0,
            "held" => bar.get_held() > 0 || bar.get_catching(),
            "live" => bar.get_live().row_count() > 0,
            "automations" => bar.get_automations(),
            "battery" => !bar.get_battery().is_empty(),
            _ => true,
        };
        let mut all: Vec<_> = named(side)
            .iter()
            .filter_map(|n| n.as_str().filter(|n| some(n)).map(SharedString::from))
            .collect();
        // Volume and brightness take the clock's place, if it has one. What is
        // being dragged also needs somewhere to go.
        let absent = |name: &str| {
            let sides = ["bar_left", "bar_middle", "bar_right"];
            !sides.iter().any(|s| named(s).iter().any(|n| n == name))
        };
        if side == "bar_middle" && bar.get_leveling() && absent("clock") {
            all.push("clock".into());
        }
        if side == "bar_left" && bar.get_catching() && absent("held") {
            all.push("held".into());
        }
        all
    }

    /// Copy what every bar shows. Nothing is drawn again unless it changed.
    fn fill_bars(&self) {
        for (screen, bar) in &self.bars {
            macro_rules! same {
                ($($set:ident $get:ident),* $(,)?) => { $(bar.$set(self.bar.$get());)* };
            }
            same!(
                set_held get_held,
                set_clock get_clock,
                set_date get_date,
                set_count get_count,
                set_quiet get_quiet,
                set_media get_media,
                set_playing get_playing,
                set_by_spaces get_by_spaces,
                set_before_clock get_before_clock,
                set_after_clock get_after_clock,
                set_by_stats get_by_stats,
                set_vitals get_vitals,
                set_wifi get_wifi,
                set_bluetooth get_bluetooth,
                set_battery get_battery,
                set_low get_low,
                set_live get_live,
                set_leveling get_leveling,
                set_level get_level,
                set_level_icon get_level_icon,
                set_level_text get_level_text,
                set_automations get_automations,
                set_catching get_catching,
            );
            for (side, now) in [
                ("bar_left", bar.get_left()),
                ("bar_middle", bar.get_middle()),
                ("bar_right", bar.get_right()),
            ] {
                let shown = self.in_bar(bar, side);
                // The same list again would make everything in it anew.
                if !now.iter().eq(shown.iter().cloned()) {
                    match side {
                        "bar_left" => bar.set_left(list(shown)),
                        "bar_middle" => bar.set_middle(list(shown)),
                        _ => bar.set_right(list(shown)),
                    }
                }
            }
            let here = *screen == self.open_on || self.bars.len() == 1;
            bar.set_open(if here { self.bar.get_open() } else { "".into() });
        }
    }

    fn layout(&mut self, host: &mut HostOf, state: Value) {
        let count = shown_spaces(&state).count();
        let shelf: Vec<u64> = state["shelf"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        // Where the next one will go, so that windows fly to the right place.
        let old = shown_spaces(&self.state).count();
        let old_shelf = self.state["shelf"].as_array().map_or(0, Vec::len);
        let moved = active_screen(&self.state) != active_screen(&state);
        if moved || (old, old_shelf) != (count, shelf.len()) {
            let holds = |side: &str| {
                let side = self.look[side].as_array();
                side.is_some_and(|s| s.iter().any(|n| n == "shelf"))
            };
            let long = self.bar_length(host);
            let along = if holds("bar_right") {
                long - 200
            } else if holds("bar_middle") {
                long / 2
            } else {
                (80 + 32 * count + 40 * shelf.len()) as i32
            };
            let half = self.bar_depth() as i32 / 2;
            let (x, y) = match self.look["bar_position"].as_str() {
                Some("bottom") => (along, host.height - half),
                Some("left") => (half, along),
                Some("right") => (host.width - half, along),
                _ => (along, half),
            };
            let _ = knead::ask(&json!({ "request": "shelf_spot", "x": x, "y": y }));
        }
        let shared = self.state["sharing"] == true;
        let desks = self.state["desks"].take();
        self.state = state;
        if desks != self.state["desks"] {
            self.desks_changed(host, &desks);
        }
        if shared != (self.state["sharing"] == true) {
            self.show_live();
            if shared && self.view == "live" && self.live == "share" {
                self.close(host);
            }
        }
        let screens = self.state["screens"].as_array().into_iter().flatten();
        if let Some(screen) = screens.clone().find(|s| s["active"] == true) {
            let size = |side: &str| screen["rect"][side].as_f64().map(|n| n.round() as i32);
            host.width = size("w").unwrap_or(host.width);
            host.height = size("h").unwrap_or(host.height);
        }
        for screen in screens.cloned().collect::<Vec<_>>() {
            self.fill_spaces(&screen);
        }
        self.check_build();
        self.find_browser();
        if self.view == "find" {
            self.refresh(host);
        }
    }
}

impl App for Shell {
    fn message(&mut self, host: &mut Host<Self>, message: Message) {
        self.receive(host, message);
        self.fill_bars();
    }

    fn escape(&mut self, host: &mut Host<Self>) {
        self.escaped(host);
        self.fill_bars();
    }
}

impl Shell {
    fn receive(&mut self, host: &mut HostOf, message: Message) {
        match message {
            Message::Knead(event) => self.told(host, event),
            Message::Gone => {
                for (screen, _) in self.bars.drain(..) {
                    host.close(&bar_on(&screen));
                }
            }
            Message::Offered(offer) => self.offered(host, offer),
            Message::Screens => {
                if let Err(error) = self.match_screens(host) {
                    tracing::warn!("a screen has no bar: {error}");
                }
            }
            Message::Run(what) => self.act(host, &what),
            Message::Edit(what, text) => self.edit(host, &what, text),
            Message::At(what, x, y) if what.starts_with("desk") => self.desk_at(&what, x, y),
            Message::At(what, x, y) => self.shot_at(host, &what, x, y),
            Message::Frame(what, frame) => self.frame(host, &what, frame),
            Message::Shot {
                title,
                size,
                kept,
                copy_only,
            } => self.stored(host, title, size, kept, copy_only),
            Message::Breadd(widgets) => {
                self.bar.set_automations(widgets.is_some());
                self.use_widgets(host, widgets.unwrap_or_default());
            }
            Message::Happened(event, data) => {
                let command = data["cmd"].as_str().unwrap_or("");
                match event.as_str() {
                    "bread.terminal.command.started" => self.command_started(host, command),
                    "bread.terminal.command.finished" => {
                        let code = data["exit_code"].as_i64().unwrap_or(0);
                        self.command_finished(host, command, code);
                    }
                    "bread.bug.panic" | "bread.bug.crash" | "bread.bug.freeze" => {
                        self.offer_report(host, &event, data["app"].as_str().unwrap_or(""));
                    }
                    "bread.bug.recovered" => {
                        self.withdraw_report(host, data["app"].as_str().unwrap_or(""));
                    }
                    _ => self.happened(&event),
                }
            }
            Message::Ran(what, why, undo) => self.ran(host, &what, &why, undo),
            Message::Recorded(file) => self.recorded(host, file),
            Message::Dropped(kind, bytes) => self.dropped(host, &kind, bytes),
            Message::DragOver(over) => self.bar.set_catching(over),
            Message::DragEnded(taken) => self.drag_ended(host, taken),
            Message::Past(found) => self.past(host, found),
            Message::Paper(path, picture) => self.paper(host, path, &picture),
            Message::Coloured(trouble) => self.coloured(host, trouble),
            Message::Lines(path, lines) => self.found_text(&path, lines),
            Message::Slide(what, value) => self.slide(host, &what, value),
            Message::Desk(name, seen) => self.desk_seen(host, &name, seen),
            Message::Bar(what, x) if what == "live:desks" => self.open(host, "desk", Some(x)),
            Message::Bar(what, x) => {
                let Some(live) = what.strip_prefix("live:") else {
                    return self.open(host, &what, Some(x));
                };
                // From one of them to the other.
                if self.view == "live" && self.live != live {
                    self.close(host);
                }
                live.clone_into(&mut self.live);
                self.open(host, "live", Some(x));
            }
            Message::Changed(topic) => {
                self.read(topic);
                if topic == Topic::Battery {
                    self.refresh(host);
                }
            }
            Message::Sound(sound) => {
                self.done(Topic::Sound);
                if let Some(sound) = sound {
                    self.sound(host, sound);
                    self.refresh(host);
                }
            }
            Message::Wifi(wifi) => {
                self.done(Topic::Wifi);
                self.wifi = wifi;
                let icon = if self.wifi.on { "wifi" } else { "nowifi" };
                self.bar.set_wifi(icon.into());
                self.refresh(host);
            }
            Message::Bluetooth(on, devices) => {
                self.done(Topic::Bluetooth);
                self.bt = (on, devices);
                self.bar.set_bluetooth(on);
                self.refresh(host);
            }
            Message::Media(media) => {
                self.done(Topic::Media);
                self.media = media;
                self.media_at = Instant::now();
                let title = self.media.as_ref().map(|m| short(&m.title, 28));
                self.bar.set_media(title.unwrap_or_default().into());
                self.bar
                    .set_playing(self.media.as_ref().is_some_and(|m| m.playing));
                self.refresh(host);
                self.tick(host);
            }
            Message::Lit(level) => {
                if self.view == "control" {
                    self.panel.set_brightness(level);
                } else {
                    self.level(host, "sun", level / 100.0, format!("{level:.0}%"));
                }
            }
            Message::Brightness(level) => {
                self.panel.set_brightness(level.unwrap_or(-1.0));
                self.fit(host);
            }
            Message::Apps(apps) => {
                self.apps = apps;
                if self.view == "find" {
                    self.refresh(host);
                }
            }
            Message::Files(query, hits) => {
                if self.view == "find" && query == self.query.trim() {
                    self.files = (query, hits);
                    self.refresh(host);
                }
            }
            Message::Web(query, hits) => {
                if self.view == "find" && query == self.query.trim() {
                    self.web = (query, hits);
                    self.refresh(host);
                }
            }
            Message::Downloads(all) => self.downloading(host, all),
            Message::Joined(_, trouble) => {
                self.trouble = trouble.unwrap_or_default();
                self.read(Topic::Wifi);
                self.refresh(host);
            }
            Message::Notice(notice) => self.notice(host, notice),
            Message::Due(due) => self.remind(host, due),
            Message::CloseNotice(id) => self.forget(host, id, 3),
            Message::Tick(tick) => match tick {
                Tick::Minute => self.minute(host),
                Tick::Vitals => self.vitals(host),
                Tick::Second => self.second(host),
                Tick::Toast => {
                    let passing = self.showing.as_ref().filter(|n| n.passing).map(|n| n.id);
                    match passing {
                        Some(id) => self.forget(host, id, 1),
                        None => self.end_toast(host),
                    }
                }
                Tick::Peek => self.show_peek(host),
                Tick::Desk if self.view == "desk" => self.look_at_desk(),
                Tick::Desk => {}
                Tick::Level => self.bar.set_leveling(false),
                Tick::Disarm => {
                    self.armed.clear();
                    self.refresh(host);
                }
                Tick::Files => {
                    let query = self.query.trim().to_owned();
                    let wanted = !query.starts_with('>') && query.len() > 2;
                    if self.view == "find" && wanted && query != self.files.0 {
                        self.files = (query.clone(), Vec::new());
                        self.web = (query.clone(), Vec::new());
                        let words = query.clone();
                        self.to.job(move || {
                            let hits = find::web(&words);
                            Message::Web(words, hits)
                        });
                        self.to.job(move || {
                            let hits = find::files(&query);
                            Message::Files(query, hits)
                        });
                    }
                }
            },
        }
    }

    fn escaped(&mut self, host: &mut HostOf) {
        if self.desk_escape() || self.leave_shot(host) {
            return;
        }
        self.close(host);
    }
}
