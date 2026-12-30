//! Reads the JSON files BOS Settings already writes. A bad entry is skipped
//! and reported; it never takes the rest of the file down with it.

use crate::{
    action::Action,
    spring::{MOTIONS, SpringConfig},
    theme::{Theme, parse_rgba, readable, rgba},
    tree::Side,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub logo: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    fn parse(names: &[String]) -> Result<Self, String> {
        let mut mods = Self::default();
        for name in names
            .iter()
            .flat_map(|n| n.split('+'))
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            match name.to_ascii_uppercase().as_str() {
                "SUPER" | "LOGO" | "MOD4" | "WIN" => mods.logo = true,
                "CTRL" | "CONTROL" => mods.ctrl = true,
                "ALT" | "MOD1" => mods.alt = true,
                "SHIFT" => mods.shift = true,
                other => return Err(format!("unknown modifier {other}")),
            }
        }
        Ok(mods)
    }

    /// Use Alt where the config says Super. Nested sessions need this because
    /// the outer desktop keeps Super for itself.
    pub fn super_to_alt(self) -> Self {
        Self {
            logo: false,
            alt: self.alt || self.logo,
            ..self
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    /// An XKB key name, matched without regard to case.
    Key(String),
    /// A Linux button code such as 272 for the left button.
    Button(u32),
    WheelUp,
    WheelDown,
}

impl Trigger {
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Key(a), Self::Key(b)) => a.eq_ignore_ascii_case(b),
            _ => self == other,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bind {
    pub mods: Mods,
    pub trigger: Trigger,
    pub action: Action,
    pub repeat: bool,
    /// What it does, in words, and what it belongs with.
    pub label: String,
    pub category: String,
}

pub fn default_mods() -> Vec<String> {
    vec!["SUPER".into()]
}

/// The keys an entry is for.
pub fn parse_keys(entry: &Value, default: &[String]) -> Result<(Mods, Trigger), String> {
    let mods = match entry.get("mods") {
        None | Some(Value::Null) => Mods::parse(default)?,
        Some(Value::String(one)) => Mods::parse(std::slice::from_ref(one))?,
        // An empty Lua table does not say whether it is a list.
        Some(Value::Object(none)) if none.is_empty() => Mods::default(),
        Some(list) => Mods::parse(
            &Vec::<String>::deserialize(list).map_err(|_| "mods must be a list of names")?,
        )?,
    };
    let trigger = match entry.get("key").and_then(Value::as_str) {
        None | Some("") => return Err("no key".into()),
        Some("mouse_up") => Trigger::WheelUp,
        Some("mouse_down") => Trigger::WheelDown,
        Some(key) => match key.strip_prefix("mouse:") {
            Some(code) => Trigger::Button(code.parse().map_err(|_| format!("bad button {key}"))?),
            None => Trigger::Key(key.into()),
        },
    };
    Ok((mods, trigger))
}

pub fn word(entry: &Value, name: &str) -> String {
    let text = entry.get(name).and_then(Value::as_str);
    text.unwrap_or_default().to_owned()
}

/// Whether holding the key repeats the action.
pub fn repeats(entry: &Value) -> bool {
    entry
        .pointer("/options/repeating")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn parse_bind(entry: &Value, default: &[String]) -> Result<Bind, String> {
    let (mods, trigger) = parse_keys(entry, default)?;
    Ok(Bind {
        mods,
        trigger,
        repeat: repeats(entry),
        label: word(entry, "label"),
        category: word(entry, "category"),
        action: Action::deserialize(entry).map_err(|e| e.to_string())?,
    })
}

/// Keys for things BOS has no binds for yet. They give way to the user's own.
pub fn knead_binds() -> Vec<Bind> {
    parse_binds(
        r#"{"bindings":[
            {"action":"overview","key":"W","label":"See every workspace","category":"workspaces"},
            {"action":"tuck","key":"S","label":"Tuck into the bar, or bring back","category":"windows"},
            {"action":"pip","key":"O","label":"Shrink to a corner, or bring back","category":"windows"},
            {"action":"stack","key":"G","label":"Stack with the next window","category":"windows"},
            {"action":"stack_next","key":"Tab","mods":["SUPER","SHIFT"],"label":"Next window in the stack","category":"windows"},
            {"action":"panel","open":"clock","key":"N","mods":["SUPER","SHIFT"],"label":"Notifications","category":"apps"},
            {"action":"panel","open":"scenes","key":"D","label":"Scenes","category":"workspaces"},
            {"action":"panel","open":"paper","key":"W","mods":["SUPER","SHIFT"],"label":"Change the wallpaper","category":"apps"},
            {"action":"panel","open":"auto","key":"A","label":"Automations and history","category":"apps"},
            {"action":"panel","open":"hold","key":"Y","label":"Drop shelf","category":"apps"},
            {"action":"panel","open":"record","key":"R","mods":["SUPER","SHIFT"],"label":"Record the screen, or stop","category":"screenshots"}
        ]}"#,
    )
    .map(|(binds, _)| binds)
    .unwrap_or_default()
}

/// Returns the usable binds, and a message for each entry that was skipped.
pub fn parse_binds(text: &str) -> anyhow::Result<(Vec<Bind>, Vec<String>)> {
    let root: Value = serde_json::from_str(text)?;
    let default_mods: Vec<String> = match root.get("default_mods") {
        Some(Value::String(one)) => vec![one.clone()],
        Some(list @ Value::Array(_)) => serde_json::from_value(list.clone())?,
        _ => self::default_mods(),
    };
    let empty = Vec::new();
    let entries = root
        .get("bindings")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let (mut binds, mut skipped) = (Vec::new(), Vec::new());
    for (index, entry) in entries.iter().enumerate() {
        match parse_bind(entry, &default_mods) {
            Ok(bind) => binds.push(bind),
            Err(why) => skipped.push(format!("bind {}: {why}", index + 1)),
        }
    }
    Ok((binds, skipped))
}

/// When the keyboard goes to another window because of the mouse. The numbers
/// are Hyprland's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    Moves = 1,
    Clicks = 2,
    Never = 3,
}

/// The parts of the shell that can look different from the rest.
const PARTS: [&str; 5] = ["bar", "panel", "notices", "hints", "capture"];
/// What can make a sound.
const SOUNDS: [&str; 5] = ["notice", "urgent", "timer", "shot", "volume"];
/// How values start that are not drawn by any part of the shell.
const WHOLE: [&str; 9] = [
    "pointer_",
    "sound_",
    "bar_",
    "tab_",
    "drop_",
    "overview_",
    "preview_",
    "lock_",
    "shadow_",
];
/// Everything that can be in the bar, where it usually is. The ones with "of"
/// are where breadd's widgets go.
const BAR: [&[&str]; 3] = [
    &[
        "workspaces",
        "search",
        "right_of_workspaces",
        "media",
        "shelf",
        "held",
    ],
    &["live", "left_of_clock", "clock", "right_of_clock"],
    &[
        "automations",
        "left_of_stats",
        "system",
        "bluetooth",
        "wifi",
        "battery",
        "control",
    ],
];

#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub gap_in: f64,
    pub gap_out: f64,
    pub border: f64,
    pub active_border: [f32; 4],
    pub inactive_border: [f32; 4],
    /// Behind text that Knead draws itself, such as tabs.
    pub panel: [f32; 4],
    pub text: [f32; 4],
    pub rounding: f64,
    pub shadow_enabled: bool,
    pub shadow: Shadow,
    pub blur_enabled: bool,
    pub blur: Blur,
    pub spring: SpringConfig,
    /// The path of a picture, or nothing for plain colour.
    pub wallpaper: String,
    /// Keep the bar away until the mouse reaches its edge of the screen.
    pub bar_autohide: bool,
    /// The screen turns with the device.
    pub turn_screen: bool,
    /// A keyboard comes up for touch where there is no other.
    pub touch_keyboard: bool,
    /// When the keyboard follows the mouse to another window.
    pub follow_mouse: Follow,
    /// Windows can be resized by their borders.
    pub resize_on_border: bool,
    /// The edge of the screen that the bar is on.
    pub bar_side: Side,
    /// Everything else Knead and the shell draw with.
    pub theme: Theme,
    /// The theme file chosen, if any.
    pub theme_name: String,
    /// The light side of the theme is used.
    pub day_side: bool,
    /// The text colour as it was asked for, before it was made readable.
    pub(crate) asked_text: [f32; 4],
    /// The theme that app icons come from, or none in particular.
    pub icon_theme: String,
    /// The mouse pointer's theme, or what the environment says.
    pub pointer_theme: String,
    /// Where the sounds come from. No theme, no sounds.
    pub sound_theme: String,
    /// Other sounds than the usual ones, by what happened.
    pub sounds: BTreeMap<String, String>,
    /// Other drawings for the shell's own icons.
    pub glyphs: BTreeMap<String, String>,
    /// What is at the left, in the middle and at the right of the bar.
    pub bar: [Vec<String>; 3],
    /// What is left out of the bar, wherever a theme puts it.
    pub bar_hidden: Vec<String>,
    /// Values that are different in one part of the shell.
    pub(crate) parts_set: Map<String, Value>,
    pub(crate) parts: BTreeMap<String, Look>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub range: f64,
    /// How quickly it fades. Higher is tighter.
    pub power: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blur {
    pub size: f64,
    pub passes: usize,
}

impl Default for Look {
    fn default() -> Self {
        let mut look = Self {
            gap_in: 5.0,
            gap_out: 10.0,
            border: 2.0,
            active_border: [0.43, 0.88, 0.78, 1.0],
            inactive_border: [0.15, 0.2, 0.22, 1.0],
            panel: [0.043, 0.063, 0.075, 1.0],
            text: [0.91, 0.945, 0.937, 1.0],
            rounding: 8.0,
            shadow_enabled: true,
            shadow: Shadow {
                range: 12.0,
                power: 3.0,
            },
            blur_enabled: true,
            blur: Blur {
                size: 6.0,
                passes: 2,
            },
            spring: SpringConfig::default(),
            wallpaper: String::new(),
            bar_autohide: false,
            turn_screen: true,
            touch_keyboard: true,
            follow_mouse: Follow::Moves,
            resize_on_border: true,
            bar_side: Side::Top,
            theme: Theme::default(),
            theme_name: String::new(),
            day_side: false,
            asked_text: [0.91, 0.945, 0.937, 1.0],
            icon_theme: String::new(),
            pointer_theme: String::new(),
            sound_theme: String::new(),
            sounds: BTreeMap::new(),
            glyphs: BTreeMap::new(),
            bar: BAR.map(|side| side.iter().map(|&name| name.into()).collect()),
            bar_hidden: Vec::new(),
            parts_set: Map::new(),
            parts: BTreeMap::new(),
        };
        look.sync_derived();
        look
    }
}

impl Look {
    /// Light colours for those that nothing was chosen for.
    fn lighten(&mut self) {
        let usual = Self::default();
        let pairs = [
            (&mut self.panel, usual.panel, [0.941, 0.957, 0.957, 1.0]),
            (
                &mut self.asked_text,
                usual.asked_text,
                [0.078, 0.114, 0.11, 1.0],
            ),
            (
                &mut self.active_border,
                usual.active_border,
                [0.055, 0.431, 0.373, 1.0],
            ),
            (
                &mut self.inactive_border,
                usual.inactive_border,
                [0.741, 0.8, 0.796, 1.0],
            ),
        ];
        for (colour, dark, light) in pairs {
            if *colour == dark {
                *colour = light;
            }
        }
        self.sync_derived();
    }

    /// Change one setting by the name it has in `settings.json`. Returns false
    /// if there is no such setting, and leaves it alone if the value is wrong.
    pub fn set(&mut self, key: &str, value: &Value) -> Result<bool, String> {
        let number = |low: f64, high: f64| {
            value
                .as_f64()
                .map(|n| n.clamp(low, high))
                .ok_or_else(|| format!("{key} must be a number"))
        };
        let on = || {
            value
                .as_bool()
                .ok_or_else(|| format!("{key} must be true or false"))
        };
        let colour = || {
            value
                .as_str()
                .and_then(parse_rgba)
                .ok_or_else(|| format!("{key} must look like rgba(88c0d0ff)"))
        };
        match key {
            "gaps_in" => self.gap_in = number(0.0, 200.0)?,
            "gaps_out" => self.gap_out = number(0.0, 200.0)?,
            "border_size" => self.border = number(0.0, 50.0)?.round(),
            "active_border" => self.active_border = colour()?,
            "inactive_border" => self.inactive_border = colour()?,
            "panel_colour" => self.panel = colour()?,
            "text_colour" => self.asked_text = colour()?,
            "rounding" => self.rounding = number(0.0, 100.0)?,
            "shadow_enabled" => self.shadow_enabled = on()?,
            "shadow_range" => self.shadow.range = number(0.0, 100.0)?,
            "shadow_render_power" => self.shadow.power = number(1.0, 4.0)?,
            "blur_enabled" => self.blur_enabled = on()?,
            "bar_autohide" => self.bar_autohide = on()?,
            "turn_screen" => self.turn_screen = on()?,
            "touch_keyboard" => self.touch_keyboard = on()?,
            "follow_mouse" => {
                // BOS Settings has also written it as text.
                let text = value.as_str().and_then(|t| t.parse().ok());
                self.follow_mouse = match value.as_u64().or(text) {
                    Some(0 | 2) => Follow::Clicks,
                    Some(1) => Follow::Moves,
                    Some(3) => Follow::Never,
                    _ => return Err("follow_mouse must be 0, 1, 2 or 3".into()),
                }
            }
            "resize_on_border" => self.resize_on_border = on()?,
            "layout" if value == "dwindle" => {}
            "layout" => return Err(format!("the layout {value} is not supported")),
            "bar_position" => {
                self.bar_side = match value.as_str() {
                    Some("top") => Side::Top,
                    Some("bottom") => Side::Bottom,
                    Some("left") => Side::Left,
                    Some("right") => Side::Right,
                    _ => return Err("bar_position must be top, bottom, left or right".into()),
                }
            }
            "blur_size" => self.blur.size = number(0.0, 20.0)?,
            "blur_passes" => self.blur.passes = number(0.0, 5.0)? as usize,
            "spring" => self.spring = parse_spring(self.spring, value)?,
            "motion" => {
                let name = value.as_str().unwrap_or_default();
                let names = || MOTIONS.map(|(name, _)| name).join(", ");
                match MOTIONS.iter().find(|(n, _)| *n == name) {
                    Some((_, spring)) => self.spring = *spring,
                    // What a spring of the user's own is told as.
                    None if name == "own" => {}
                    None => return Err(format!("motion must be one of {}", names())),
                }
            }
            "bar_left" => self.bar[0] = parse_bar(key, value)?,
            "bar_middle" => self.bar[1] = parse_bar(key, value)?,
            "bar_right" => self.bar[2] = parse_bar(key, value)?,
            "bar_hidden" => self.bar_hidden = parse_bar(key, value)?,
            "parts" => {
                let parts = value.as_object().ok_or("parts must be a table")?;
                self.parts_set = self.check_parts(parts)?;
            }
            "tone" => match value.as_str().map(str::to_lowercase).as_deref() {
                Some("light") => self.day_side = true,
                Some("dark") => self.day_side = false,
                _ => return Err("tone must be light or dark".into()),
            },
            "icon_theme" => self.icon_theme = parse_name(key, value)?,
            "pointer_theme" => self.pointer_theme = parse_name(key, value)?,
            "sound_theme" => self.sound_theme = parse_name(key, value)?,
            "sounds" => {
                let all = parse_words(key, value)?;
                if let Some(name) = all.keys().find(|n| !SOUNDS.contains(&n.as_str())) {
                    let known = SOUNDS.join(", ");
                    return Err(format!("there is no sound for {name}: use {known}"));
                }
                self.sounds = all;
            }
            "glyphs" => {
                let all = parse_words(key, value)?;
                let path = |c: char| "MmLlHhVvCcSsQqTtAaZz0123456789eE+-., ".contains(c);
                if let Some((name, _)) = all.iter().find(|(_, d)| !d.chars().all(path)) {
                    return Err(format!("the glyph {name} is not the path of a drawing"));
                }
                self.glyphs = all;
            }
            "wallpaper" => {
                self.wallpaper = value
                    .as_str()
                    .ok_or("wallpaper must be the path of a picture")?
                    .to_owned();
            }
            "theme" => {
                self.theme_name = value
                    .as_str()
                    .ok_or("theme must be the name of a theme file")?
                    .to_owned();
            }
            _ => {
                if !self.theme.set(key, value)? {
                    return Ok(false);
                }
            }
        }
        self.sync_derived();
        Ok(true)
    }

    fn sync_derived(&mut self) {
        self.text = readable(self.asked_text, self.panel, self.theme.contrast);
        self.theme.sync(self.panel, self.text, self.active_border);
        self.parts = self
            .parts_set
            .keys()
            .map(|p| (p.clone(), self.part_of(p)))
            .collect();
    }

    /// Refuses a part, or a value in it, that would do nothing.
    fn check_parts(&self, parts: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        for (part, values) in parts {
            if !PARTS.contains(&part.as_str()) {
                return Err(format!("{part} is not a part: use {}", PARTS.join(", ")));
            }
            let values = values.as_object();
            let values = values.ok_or_else(|| format!("the part {part} must be a table"))?;
            let mut trial = Theme::default();
            for (key, value) in values {
                let whole = WHOLE.iter().any(|start| key.starts_with(start));
                let known = match key.as_str() {
                    "panel_colour" | "text_colour" | "active_border" => {
                        value.as_str().and_then(parse_rgba).is_some()
                    }
                    _ => {
                        !whole
                            && trial
                                .set(key, value)
                                .map_err(|why| format!("{part}: {why}"))?
                    }
                };
                if !known {
                    return Err(format!("{part}: {key} cannot be changed for one part"));
                }
            }
        }
        Ok(parts.clone())
    }

    fn part_of(&self, part: &str) -> Look {
        let mut look = self.clone();
        look.parts_set.clear();
        look.parts.clear();
        for (key, value) in self.parts_set[part].as_object().into_iter().flatten() {
            let _ = look.set(key, value);
        }
        look
    }

    /// How one part of the shell looks.
    pub fn part(&self, name: &str) -> &Look {
        self.parts.get(name).unwrap_or(self)
    }

    /// What the shell is told: every setting, and in `dressed` what the parts
    /// that differ look like.
    pub fn told(&self) -> Value {
        let mut all = self.all();
        let dressed = self
            .parts
            .iter()
            .map(|(name, look)| (name.clone(), look.all()));
        all["dressed"] = Value::Object(dressed.collect());
        all
    }

    /// Every setting, by the name `set` takes.
    pub fn all(&self) -> Value {
        let mut all = serde_json::json!({
            "gaps_in": self.gap_in,
            "gaps_out": self.gap_out,
            "border_size": self.border,
            "active_border": rgba(self.active_border),
            "inactive_border": rgba(self.inactive_border),
            "panel_colour": rgba(self.panel),
            "text_colour": rgba(self.text),
            "rounding": self.rounding,
            "shadow_enabled": self.shadow_enabled,
            "shadow_range": self.shadow.range,
            "shadow_render_power": self.shadow.power,
            "blur_enabled": self.blur_enabled,
            "blur_size": self.blur.size,
            "blur_passes": self.blur.passes,
            "spring": self.spring,
            "wallpaper": self.wallpaper,
            "bar_autohide": self.bar_autohide,
            "turn_screen": self.turn_screen,
            "touch_keyboard": self.touch_keyboard,
            "follow_mouse": self.follow_mouse as u8,
            "resize_on_border": self.resize_on_border,
            "bar_position": match self.bar_side {
                Side::Top => "top",
                Side::Bottom => "bottom",
                Side::Left => "left",
                Side::Right => "right",
            },
            "theme": self.theme_name,
            "tone": if self.day_side { "light" } else { "dark" },
            "icon_theme": self.icon_theme,
            "pointer_theme": self.pointer_theme,
            "sound_theme": self.sound_theme,
            "sounds": self.sounds,
            "glyphs": self.glyphs,
            "motion": MOTIONS.iter().find(|(_, s)| *s == self.spring).map_or("own", |(n, _)| n),
            "bar_left": self.bar[0],
            "bar_middle": self.bar[1],
            "bar_right": self.bar[2],
            "bar_hidden": self.bar_hidden,
            "parts": self.parts_set,
        });
        if let Some(all) = all.as_object_mut() {
            all.extend(self.theme.all());
        }
        all
    }

    /// How far the bar reaches into the screen.
    pub fn bar_depth(&self) -> f64 {
        match self.bar_side {
            Side::Top | Side::Bottom => self.theme.bar_height,
            Side::Left | Side::Right => self.theme.bar_width,
        }
    }

    /// Dark or light, whichever can be read on top of the accent colour.
    pub fn on_accent(&self) -> [f32; 4] {
        self.theme.on_accent
    }

    pub fn shadow(&self) -> Option<Shadow> {
        (self.shadow_enabled && self.shadow.range > 0.0).then_some(self.shadow)
    }

    pub fn blur(&self) -> Option<Blur> {
        (self.blur_enabled && self.blur.size > 0.0 && self.blur.passes > 0).then_some(self.blur)
    }
}

/// The name of a theme that is a folder somewhere.
fn parse_name(key: &str, value: &Value) -> Result<String, String> {
    let name = value.as_str().filter(|n| !n.contains('/') && *n != "..");
    let name = name.ok_or_else(|| format!("{key} must be the name of a theme"))?;
    Ok(name.trim().to_owned())
}

fn parse_words(key: &str, value: &Value) -> Result<BTreeMap<String, String>, String> {
    BTreeMap::deserialize(value).map_err(|_| format!("{key} must be a table of words"))
}

fn parse_bar(side: &str, value: &Value) -> Result<Vec<String>, String> {
    let names = Vec::<String>::deserialize(value);
    let names = names.map_err(|_| format!("{side} must be a list of names"))?;
    match names.iter().find(|n| !BAR.concat().contains(&n.as_str())) {
        Some(name) => Err(format!(
            "the bar has no {name}: use {}",
            BAR.concat().join(", ")
        )),
        None => Ok(names),
    }
}

fn parse_spring(mut spring: SpringConfig, value: &Value) -> Result<SpringConfig, String> {
    let wrong = "spring must be a table with stiffness and damping";
    spring.instant = value["instant"] == true;
    for (key, value) in value.as_object().ok_or(wrong)? {
        if key == "instant" {
            continue;
        }
        let number = value.as_f64().ok_or(wrong)?;
        match key.as_str() {
            "stiffness" => spring.stiffness = number.clamp(10.0, 5000.0),
            // Any less and windows would wobble for many seconds.
            "damping" => spring.damping = number.clamp(4.0, 200.0),
            _ => return Err(format!("a spring has no {key}")),
        }
    }
    Ok(spring)
}

/// Reads `settings.json`. Wrong values keep their default and are reported.
/// Settings that Knead does not have yet are ignored.
pub fn parse_look(text: &str) -> anyhow::Result<(Look, Vec<String>)> {
    let mut look = Look::default();
    let skipped = add_look(&mut look, text)?;
    Ok((look, skipped))
}

/// How the keyboard, mouse and touchpad behave on a real screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub natural_scroll: bool,
    pub tap: bool,
    /// From -1 to 1.
    pub sensitivity: f64,
    pub scroll_factor: f64,
    /// The touchpad does nothing while keys are pressed.
    pub quiet_typing: bool,
    /// The corners of the touchpad are buttons, instead of counting fingers.
    pub click_corners: bool,
}

impl Default for Inputs {
    fn default() -> Self {
        Self {
            layout: String::new(),
            variant: String::new(),
            options: String::new(),
            natural_scroll: true,
            tap: true,
            sensitivity: 0.0,
            scroll_factor: 1.0,
            quiet_typing: true,
            click_corners: false,
        }
    }
}

/// Anything missing or wrong keeps its default.
pub fn parse_inputs(text: &str) -> Inputs {
    let all: Value = serde_json::from_str(text).unwrap_or_default();
    let on = |name: &str| all[name].as_bool().unwrap_or(true);
    Inputs {
        layout: word(&all, "kb_layout"),
        variant: word(&all, "kb_variant"),
        options: word(&all, "kb_options"),
        natural_scroll: on("natural_scroll"),
        tap: on("tap_to_click"),
        sensitivity: all["sensitivity"].as_f64().unwrap_or(0.0).clamp(-1.0, 1.0),
        ..Inputs::default()
    }
}

/// Use what BOS Settings keeps in `bos-settings-v2.json`, which it has Hyprland
/// read last.
pub fn add_inputs(inputs: &mut Inputs, text: &str) {
    let all: Value = serde_json::from_str(text).unwrap_or_default();
    let on = |name: &str, now: bool| all[name].as_bool().unwrap_or(now);
    let number = |name: &str, now: f64| all[name].as_f64().unwrap_or(now);
    inputs.natural_scroll = on("natural_scroll", inputs.natural_scroll);
    inputs.tap = on("tap_to_click", inputs.tap);
    inputs.quiet_typing = on("disable_while_typing", inputs.quiet_typing);
    inputs.sensitivity = number("pointer_speed", inputs.sensitivity).clamp(-1.0, 1.0);
    inputs.scroll_factor = number("scroll_factor", inputs.scroll_factor).clamp(0.1, 5.0);
    inputs.click_corners = all["click_method"] == "buttonareas";
}

/// Apply a file of settings on top of others. Returns what was wrong with any
/// that were left out.
pub fn add_look(look: &mut Look, text: &str) -> anyhow::Result<Vec<String>> {
    let root: serde_json::Map<String, Value> = serde_json::from_str(text)?;
    let mut wrong = Vec::new();
    for (key, value) in &root {
        match look.set(key, value) {
            Ok(false) if !INPUTS.contains(&key.as_str()) => {
                wrong.push(format!("{key} is not supported"));
            }
            Ok(_) => {}
            Err(why) => wrong.push(why),
        }
    }
    Ok(wrong)
}

/// What [`parse_inputs`] reads.
const INPUTS: [&str; 6] = [
    "kb_layout",
    "kb_variant",
    "kb_options",
    "natural_scroll",
    "tap_to_click",
    "sensitivity",
];

/// What someone needs to use the computer at all, from `bos-settings-v2.json`.
/// It wins over any theme.
pub fn add_needs(look: &mut Look, text: &str) {
    let all: Value = serde_json::from_str(text).unwrap_or_default();
    if all["reduce_motion"] == true {
        look.spring.instant = true;
    }
    if all["stronger_borders"] == true {
        look.border = look.border.max(4.0);
    }
    // The file always holds a size, so the usual one says nothing.
    if let Some(size) = all["cursor_size"].as_f64().filter(|s| *s != 24.0) {
        look.theme.pointer_size = size.clamp(8.0, 256.0);
    }
    look.sync_derived();
}

/// What the wallpaper picker works out from a picture.
const PICKED: [&str; 4] = [
    "active_border",
    "inactive_border",
    "panel_colour",
    "text_colour",
];

/// Put a theme on top of `settings.json`, and then what was chosen in the panel.
/// Colours picked from the wallpaper give way to any the theme has of its own.
/// Returns what was wrong with the theme.
pub fn dress(
    look: &mut Look,
    theme: &Map<String, Value>,
    chosen: &Map<String, Value>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    if look.day_side {
        look.lighten();
    }
    for (key, value) in theme {
        match look.set(key, value) {
            Ok(true) if key == "tone" => wrong.push("a theme cannot choose its own side".into()),
            Ok(true) => {}
            Ok(false) => wrong.push(format!("there is no setting called \"{key}\"")),
            Err(why) => wrong.push(why),
        }
    }
    for (key, value) in chosen {
        // The picker's note of which kind it made. The colours say so too.
        let note = key == "day" || key == "tone";
        if !note && !(PICKED.contains(&key.as_str()) && theme.contains_key(key)) {
            let _ = look.set(key, value);
        }
    }
    wrong
}

/// Programs whose work Knead or its panel does, and those that only make sense
/// in Hyprland.
const NOT_HERE: [&str; 10] = [
    "breadbar",
    "breadbox",
    "breadpad",
    "breadpaper",
    "breadshot",
    "awww",
    "awww-daemon",
    "hyprctl",
    "hyprpaper",
    "watch_hypr_scripts.sh",
];

/// The commands in `autostart.json` to start, and the ones to leave out here.
pub fn parse_autostart(text: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let all: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let extra = all["extra"].as_array().ok_or("there is no list in it")?;
    let commands = extra
        .iter()
        .filter(|entry| entry["enabled"].as_bool().unwrap_or(true))
        .filter_map(|entry| entry["command"].as_str())
        .filter(|command| !command.trim().is_empty());
    Ok(commands.map(ToOwned::to_owned).partition(|command| {
        !command
            .split(|c: char| c.is_whitespace() || ";&|()'\"".contains(c))
            .map(|word| word.rsplit('/').next().unwrap_or(word))
            .any(|word| NOT_HERE.contains(&word))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Direction, WorkspaceRef};

    #[test]
    fn bos_binds_load_and_bad_ones_are_skipped() {
        let (binds, skipped) = parse_binds(
            r#"{"default_mods":"SUPER","bindings":[
                {"action":"exec","command":"kitty","key":"RETURN","label":"Open a terminal","category":"apps"},
                {"action":"focus","direction":"left","key":"h","mods":["SUPER"]},
                {"action":"focus","workspace":"e+1","key":"mouse_down"},
                {"action":"move","workspace":10,"key":"0","mods":["SUPER","SHIFT"]},
                {"action":"resize_dir","x":30,"y":0,"key":"right","mods":["SUPER","CTRL"],"options":{"repeating":true}},
                {"action":"exec","command":"mute","key":"XF86AudioMute","mods":[]},
                {"action":"drag","key":"mouse:272","options":{"mouse":true}},
                {"action":"teleport","key":"T"},
                {"action":"move","workspace":0,"key":"Z"},
                {"action":"close","key":"Q","mods":["HYPER"]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(binds.len(), 7);
        assert_eq!(skipped.len(), 3);
        assert!(skipped[0].starts_with("bind 8:"));
        assert!(binds[0].mods.logo);
        assert_eq!(
            binds[1].action,
            Action::Focus {
                direction: Some(Direction::Left),
                workspace: None
            }
        );
        assert_eq!(binds[2].trigger, Trigger::WheelDown);
        assert_eq!(
            binds[2].action,
            Action::Focus {
                direction: None,
                workspace: Some(WorkspaceRef::Relative(1))
            }
        );
        assert!(binds[4].repeat);
        assert_eq!(binds[5].mods, Mods::default(), "explicitly no modifiers");
        assert_eq!(binds[6].trigger, Trigger::Button(272));
    }

    #[test]
    fn look_keeps_defaults_for_bad_values() {
        let (look, skipped) = parse_look(
            r#"{"gaps_in":0,"gaps_out":-4,"border_size":"thick","active_border":"rgba(88c0d0ff)","inactive_border":"blue"}"#,
        )
        .unwrap();
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        assert_eq!((look.gap_in, look.gap_out), (0.0, 0.0));
        assert_eq!(look.border, Look::default().border);
        assert_eq!(look.active_border[3], 1.0);
        assert!((look.active_border[0] - 0x88 as f32 / 255.0).abs() < 1e-6);
        assert_eq!(look.inactive_border, Look::default().inactive_border);
        assert_eq!(look.blur(), Look::default().blur());
    }

    #[test]
    fn built_in_binds_are_valid() {
        assert_eq!(knead_binds().len(), 11);
    }

    #[test]
    fn settings_read_back_as_they_were_set() {
        let mut look = Look::default();
        look.set("active_border", &"rgba(88c0d080)".into()).unwrap();
        let all = look.all();
        assert_eq!(all["active_border"], "rgba(88c0d080)");
        let mut copy = Look::default();
        for (key, value) in all.as_object().unwrap() {
            assert_eq!(copy.set(key, value), Ok(true), "{key}");
        }
        assert_eq!(copy.all(), all);
    }

    #[test]
    fn the_default_theme_matches_what_was_drawn_before() {
        let all = Look::default().all();
        assert_eq!(all["panel_colour"], "rgba(0b1013ff)");
        assert_eq!(all["text_colour"], "rgba(e8f1efff)");
        assert_eq!(all["active_border"], "rgba(6ee0c7ff)");
        assert_eq!(all["on_accent"], "rgba(06201bff)");
        assert_eq!(all["red"], "rgba(ff8674ff)");
        assert_eq!(all["day"], false);
        assert_eq!(all["font"], "Varela Round");
        assert_eq!(all["mono"], "JetBrainsMono Nerd Font");
        assert_eq!(all["text_body"], 13.5);
        assert_eq!(all["radius_card"], 14.0);
        assert_eq!(all["space_base"], 8.0);
        assert_eq!(all["border_focus"], 2.0);
        assert_eq!(all["bar_height"], 40.0);
        assert_eq!(all["panel_radius"], 20.0);
        assert_eq!(all["shadow_colour"], "rgba(1a1a1aed)");
    }

    #[test]
    fn theme_roles_follow_colours_and_keep_overrides() {
        let mut look = Look::default();
        look.set("panel_colour", &"rgba(eeeeeeff)".into()).unwrap();
        assert_eq!(look.all()["day"], true);
        assert_eq!(look.all()["red"], "rgba(b3261eff)");
        look.set("red", &"rgba(123456ff)".into()).unwrap();
        look.set("panel_colour", &"rgba(0b1013ff)".into()).unwrap();
        assert_eq!(look.all()["day"], false);
        assert_eq!(look.all()["red"], "rgba(123456ff)");
        let before = look.all()["slider_fill"].clone();
        look.set("opacity_slider_fill", &serde_json::json!(0.9))
            .unwrap();
        assert_ne!(look.all()["slider_fill"], before);
        assert!(look.set("radius_card", &serde_json::json!("big")).is_err());
        assert!(!look.set("not_a_token", &serde_json::json!(1)).unwrap());
    }

    #[test]
    fn the_light_side_is_light_without_a_wallpaper() {
        let mut look = Look {
            day_side: true,
            ..Look::default()
        };
        assert!(dress(&mut look, &Map::new(), &Map::new()).is_empty());
        let all = look.all();
        assert_eq!(all["day"], true);
        let least = look.theme.contrast;
        for (a, b) in [(look.text, look.panel), (look.active_border, look.panel)] {
            assert!(crate::theme::contrast(a, b) >= least, "{a:?} on {b:?}");
        }

        // What was chosen stays.
        let mut look = Look {
            day_side: true,
            ..Look::default()
        };
        let dark = serde_json::json!({ "panel_colour": "rgba(101820ff)" });
        dress(&mut look, dark.as_object().unwrap(), &Map::new());
        assert_eq!(look.all()["panel_colour"], "rgba(101820ff)");
    }

    #[test]
    fn a_theme_wins_over_the_wallpaper_only_where_it_has_colours() {
        let map = |v: Value| v.as_object().cloned().unwrap();
        let picked = map(serde_json::json!({
            "panel_colour": "rgba(eeeeeeff)", "text_colour": "rgba(111111ff)",
            "day": false, "tone": "Light", "radius_card": 3,
        }));
        let theme = map(serde_json::json!({ "text_colour": "rgba(222222ff)", "radius_card": 9 }));
        let mut look = Look::default();
        assert!(dress(&mut look, &theme, &picked).is_empty());
        let all = look.all();
        assert_eq!(all["panel_colour"], "rgba(eeeeeeff)");
        assert_eq!(all["text_colour"], "rgba(222222ff)");
        assert_eq!(
            (&all["radius_card"], &all["day"]),
            (&3.0.into(), &true.into())
        );
        let wrong = map(serde_json::json!({ "radius_card": "big", "nonsense": 1 }));
        assert_eq!(dress(&mut look, &wrong, &Map::new()).len(), 2);
    }

    #[test]
    fn what_settings_writes_is_used_or_reported() {
        let text = r#"{"follow_mouse":"2","resize_on_border":false,"layout":"dwindle",
            "kb_layout":"us","natural_scroll":true,"gaps_in":3}"#;
        let (look, wrong) = parse_look(text).unwrap();
        assert!(wrong.is_empty(), "{wrong:?}");
        assert_eq!(
            (look.follow_mouse, look.resize_on_border),
            (Follow::Clicks, false)
        );
        let text = r#"{"layout":"master","toaster":1,"follow_mouse":9}"#;
        assert_eq!(parse_look(text).unwrap().1.len(), 3);
    }

    #[test]
    fn needs_win_over_a_theme() {
        let mut look = Look::default();
        add_needs(&mut look, r#"{"cursor_size":24}"#);
        assert_eq!(look, Look::default());
        let needs = r#"{"reduce_motion":true,"stronger_borders":true,"cursor_size":48}"#;
        add_needs(&mut look, needs);
        let all = look.all();
        assert_eq!(
            (&all["border_size"], &all["pointer_size"]),
            (&4.0.into(), &48.0.into())
        );
        assert!(look.spring.instant);
    }

    #[test]
    fn one_part_can_look_different() {
        let mut look = Look::default();
        let parts =
            serde_json::json!({ "bar": { "panel_colour": "rgba(eeeeeeff)", "radius_control": 4 } });
        look.set("parts", &parts).unwrap();
        let told = look.told();
        assert_eq!(told["panel_colour"], "rgba(0b1013ff)");
        let bar = &told["dressed"]["bar"];
        assert_eq!(
            (&bar["day"], &bar["radius_control"]),
            (&true.into(), &4.0.into())
        );
        // The rest of it still follows the whole.
        look.set("text_body", &20.into()).unwrap();
        assert_eq!(look.told()["dressed"]["bar"]["text_body"], 20.0);
        assert_eq!(look.part("panel").panel, look.panel);
        for wrong in [
            r#"{"door":{}}"#,
            r#"{"bar":{"bar_height":50}}"#,
            r#"{"bar":{"red":1}}"#,
            r#"{"bar":3}"#,
        ] {
            let wrong: Value = serde_json::from_str(wrong).unwrap();
            assert!(look.set("parts", &wrong).is_err(), "{wrong}");
        }
        assert_eq!(look.all()["parts"], parts);
    }

    #[test]
    fn weak_text_is_made_readable_unless_told_not_to() {
        let mut look = Look::default();
        let plain = look.all();
        look.set("contrast", &1.into()).unwrap();
        let mut free = look.all();
        free["contrast"] = plain["contrast"].clone();
        assert_eq!(free, plain, "the usual look is readable by itself");
        look.set("text_colour", &"rgba(303030ff)".into()).unwrap();
        assert_eq!(look.all()["text_colour"], "rgba(303030ff)");
        look.set("contrast", &4.5.into()).unwrap();
        assert_ne!(look.all()["text_colour"], "rgba(303030ff)");
        // Enough on this, so what was asked for comes back.
        look.set("panel_colour", &"rgba(eeeeeeff)".into()).unwrap();
        assert_eq!(look.all()["text_colour"], "rgba(303030ff)");
    }

    #[test]
    fn icons_pointer_and_sounds_are_checked() {
        let mut look = Look::default();
        let good = [
            ("icon_theme", serde_json::json!("Papirus")),
            ("pointer_size", serde_json::json!(32)),
            (
                "sounds",
                serde_json::json!({ "shot": "bell", "volume": "" }),
            ),
            ("glyphs", serde_json::json!({ "search": "M4 4h16v16z" })),
            ("tone", serde_json::json!("Light")),
        ];
        for (key, value) in good {
            assert_eq!(look.set(key, &value), Ok(true), "{key}");
        }
        assert!(look.day_side);
        let wrong = [
            ("icon_theme", serde_json::json!("../x")),
            ("sounds", serde_json::json!({ "door": "bell" })),
            ("glyphs", serde_json::json!({ "search": "<svg>" })),
            ("tone", serde_json::json!("pink")),
        ];
        for (key, value) in wrong {
            assert!(look.set(key, &value).is_err(), "{key}");
        }
    }

    #[test]
    fn the_bar_and_motion_are_chosen_by_name() {
        let mut look = Look::default();
        look.set("bar_right", &serde_json::json!(["clock", "battery"]))
            .unwrap();
        assert_eq!(
            look.all()["bar_right"],
            serde_json::json!(["clock", "battery"])
        );
        assert!(
            look.set("bar_left", &serde_json::json!(["toaster"]))
                .is_err()
        );
        assert_eq!(look.all()["motion"], "usual");
        // Chosen by the user, so a theme with its own order does not undo it.
        let map = |v: Value| v.as_object().unwrap().clone();
        let theme = map(serde_json::json!({ "bar_right": ["system", "wifi"] }));
        let chosen = map(serde_json::json!({ "bar_hidden": ["system"], "bar_position": "bottom" }));
        assert!(dress(&mut look, &theme, &chosen).is_empty());
        assert_eq!(look.all()["bar_hidden"], serde_json::json!(["system"]));
        assert_eq!(
            look.all()["bar_right"],
            serde_json::json!(["system", "wifi"])
        );
        assert_eq!(look.bar_side, Side::Bottom);
        look.set("motion", &"none".into()).unwrap();
        assert!(look.spring.instant);
        look.set("spring", &serde_json::json!({ "stiffness": 99 }))
            .unwrap();
        assert!(!look.spring.instant && look.all()["motion"] == "own");
        assert!(look.set("motion", &"wild".into()).is_err());
    }

    #[test]
    fn effects_can_be_changed_and_turned_off() {
        let (look, _) = parse_look(
            r#"{"rounding":0,"shadow_range":8,"shadow_render_power":9,"blur_enabled":false}"#,
        )
        .unwrap();
        assert_eq!(look.rounding, 0.0);
        assert_eq!(
            look.shadow(),
            Some(Shadow {
                range: 8.0,
                power: 4.0
            })
        );
        assert_eq!(look.blur(), None);
        assert_eq!(parse_look(r#"{"blur_passes":0}"#).unwrap().0.blur(), None);
    }

    #[test]
    fn preferences_win_over_settings() {
        let mut inputs = parse_inputs(r#"{"natural_scroll":true,"sensitivity":0.5}"#);
        add_inputs(&mut inputs, "not json");
        assert_eq!((inputs.natural_scroll, inputs.sensitivity), (true, 0.5));
        let text = r#"{"natural_scroll":false,"pointer_speed":-3,"scroll_factor":2,"click_method":"buttonareas","disable_while_typing":false}"#;
        add_inputs(&mut inputs, text);
        assert_eq!((inputs.natural_scroll, inputs.sensitivity), (false, -1.0));
        assert_eq!((inputs.scroll_factor, inputs.click_corners), (2.0, true));
        assert!(inputs.tap && !inputs.quiet_typing);
    }

    #[test]
    fn autostart_leaves_out_what_knead_does_itself() {
        let text = r#"{"extra":[
            {"command":"breadbar","enabled":true},
            {"command":"hypridle"},
            {"command":"bash -c 'command -v breadshot >/dev/null && exec breadshot listen'"},
            {"command":"/home/me/.config/hypr/watch_hypr_scripts.sh","enabled":true},
            {"command":"waydroid session start","enabled":false},
            {"command":"breadhelp --autostart","enabled":true},
            {"command":" "}, {"label":"no command"}
        ]}"#;
        let (start, left_out) = parse_autostart(text).unwrap();
        assert_eq!(start, ["hypridle", "breadhelp --autostart"]);
        assert_eq!(left_out.len(), 3);
        assert!(parse_autostart("{}").is_err());
    }
}
