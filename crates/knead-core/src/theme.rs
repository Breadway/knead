//! The theme values Knead holds for itself and the shell.
//!
//! Every colour, font, text size, corner, spacing, border and opacity lives
//! here, by the role it has. The shell receives the same names over its
//! `settings` event. Values left out keep their default; changing a base
//! colour updates the roles that follow from it unless they were set on
//! purpose.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

/// `rgba(rrggbbaa)`, with the colour channels premultiplied in floats.
pub(crate) fn parse_rgba(text: &str) -> Option<[f32; 4]> {
    let hex = text.trim().strip_prefix("rgba(")?.strip_suffix(')')?;
    if hex.len() != 8 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    let [r, g, b, a] = n.to_be_bytes().map(|c| f32::from(c) / 255.0);
    Some([r * a, g * a, b * a, a])
}

/// The reverse of [`parse_rgba`].
pub(crate) fn rgba([r, g, b, a]: [f32; 4]) -> String {
    let byte = |c: f32| (c * 255.0).round().clamp(0.0, 255.0) as u8;
    let full = |c: f32| byte(if a > 0.0 { c / a } else { 0.0 });
    format!(
        "rgba({:02x}{:02x}{:02x}{:02x})",
        full(r),
        full(g),
        full(b),
        byte(a)
    )
}

fn unpremultiply([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    if a > 0.0 {
        [r / a, g / a, b / a, a]
    } else {
        [0.0; 4]
    }
}

fn premultiply([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    [r * a, g * a, b * a, a]
}

/// As Slint sees a colour after it arrives from `rgba(...)`.
fn quantize(colour: [f32; 4]) -> [f32; 4] {
    let [r, g, b, a] = unpremultiply(colour);
    let q = |v: f32| ((v * 255.0).round().clamp(0.0, 255.0)) / 255.0;
    premultiply([q(r), q(g), q(b), q(a)])
}

/// Slint's `colour.mix(other, factor)`: `factor` is how much of the first.
fn mix(first: [f32; 4], other: [f32; 4], factor: f64) -> [f32; 4] {
    let (col, other) = (unpremultiply(first), unpremultiply(other));
    let original = factor as f32;
    let normal = 2.0 * original - 1.0;
    let distance = col[3] - other[3];
    let by_distance = normal * distance;
    let combined = if by_distance == -1.0 {
        normal
    } else {
        (normal + distance) / (1.0 + by_distance)
    };
    let channel = (combined + 1.0) / 2.0;
    let lerp = |a: f32, b: f32, f: f32| (a * f + b * (1.0 - f)).clamp(0.0, 1.0);
    premultiply([
        lerp(col[0], other[0], channel),
        lerp(col[1], other[1], channel),
        lerp(col[2], other[2], channel),
        lerp(col[3], other[3], original),
    ])
}

fn with_alpha(colour: [f32; 4], alpha: f64) -> [f32; 4] {
    let [r, g, b, _] = unpremultiply(colour);
    premultiply([r, g, b, alpha as f32])
}

/// Dark letters or white, whichever can be read on `colour`.
fn is_light(colour: [f32; 4]) -> bool {
    let [r, g, b, _] = unpremultiply(colour);
    let byte = |c: f32| (c * 255.0).round();
    0.3 * byte(r) + 0.59 * byte(g) + 0.11 * byte(b) > 115.0
}

fn opaque(hex: u32) -> [f32; 4] {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        1.0,
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub on_accent: [f32; 4],
    pub raise: [f32; 4],
    pub raise2: [f32; 4],
    pub mute: [f32; 4],
    pub red: [f32; 4],
    pub amber: [f32; 4],
    pub green: [f32; 4],
    pub blue: [f32; 4],
    pub pink: [f32; 4],
    pub teal: [f32; 4],
    pub button_hover: [f32; 4],
    pub scene_tile: [f32; 4],
    pub slider_fill: [f32; 4],
    pub line_rest: [f32; 4],
    pub line_hover: [f32; 4],
    pub shade: [f32; 4],
    pub backdrop: [f32; 4],
    pub bare: [f32; 4],
    pub mark_hide: [f32; 4],
    pub on_red: [f32; 4],
    pub shadow_colour: [f32; 4],
    pub day: bool,
    pub font: String,
    pub mono: String,
    pub text_badge: f64,
    pub text_note: f64,
    pub text_label: f64,
    pub text_body: f64,
    pub text_clock: f64,
    pub text_input: f64,
    pub text_heading: f64,
    pub text_display: f64,
    pub text_cursor: f64,
    pub radius_hairline: f64,
    pub radius_dot: f64,
    pub radius_bar: f64,
    pub radius_mark: f64,
    pub radius_key: f64,
    pub radius_tile: f64,
    pub radius_chip: f64,
    pub radius_control: f64,
    pub radius_circle: f64,
    pub radius_row: f64,
    pub radius_card: f64,
    pub radius_panel: f64,
    pub space_none: f64,
    pub space_adjacent: f64,
    pub space_tighter: f64,
    pub space_tight: f64,
    pub space_compact: f64,
    pub space_snug: f64,
    pub space_small: f64,
    pub space_base: f64,
    pub space_medium: f64,
    pub space_large: f64,
    pub space_wider: f64,
    pub space_wide: f64,
    pub space_section: f64,
    pub space_gutter: f64,
    pub space_hints: f64,
    pub space_hints_column: f64,
    pub space_note_action: f64,
    pub border_none: f64,
    pub border_thin: f64,
    pub border_card: f64,
    pub border_focus: f64,
    pub border_strong: f64,
    pub tint_surface: f64,
    pub tint_surface_high: f64,
    pub tint_muted: f64,
    pub opacity_button_hover: f64,
    pub opacity_scene_tile: f64,
    pub opacity_slider_fill: f64,
    pub opacity_line: f64,
    pub opacity_line_hover: f64,
    pub opacity_ring: f64,
    pub bar_height: f64,
    pub bar_clock_x: f64,
    pub bar_clock_y: f64,
    pub tab_height: f64,
    pub tab_room: f64,
    pub tab_pad: f64,
    pub tab_radius: f64,
    pub tab_text: f64,
    pub tab_plate_alpha: f64,
    pub tab_label_alpha: f64,
    pub drop_text: f64,
    pub drop_radius: f64,
    pub drop_width: f64,
    pub drop_height: f64,
    pub overview_number_size: f64,
    pub overview_number_radius: f64,
    pub overview_number_height: f64,
    pub overview_number_width: f64,
    pub overview_number_inset: f64,
    pub overview_plate_radius: f64,
    pub overview_plate_gap: f64,
    pub overview_plate_alpha: f64,
    pub overview_name_size: f64,
    pub overview_name_gap: f64,
    pub overview_name_pad: f64,
    pub overview_border: f64,
    pub preview_fill_alpha: f64,
    pub preview_border: f64,
    pub lock_clock_at: f64,
    pub lock_clock_size: f64,
    pub lock_clock_width: f64,
    pub panel_radius: f64,
    pub curve: f64,
    /// Roles set on purpose, which changing a base colour must not overwrite.
    customized: BTreeSet<&'static str>,
}

impl Default for Theme {
    fn default() -> Self {
        Self::new()
    }
}

impl Theme {
    pub fn new() -> Self {
        Self {
            on_accent: [0.0; 4],
            raise: [0.0; 4],
            raise2: [0.0; 4],
            mute: [0.0; 4],
            red: [0.0; 4],
            amber: [0.0; 4],
            green: [0.0; 4],
            blue: [0.0; 4],
            pink: [0.0; 4],
            teal: [0.0; 4],
            button_hover: [0.0; 4],
            scene_tile: [0.0; 4],
            slider_fill: [0.0; 4],
            line_rest: [0.0; 4],
            line_hover: [0.0; 4],
            shade: [0.0, 0.0, 0.0, 115.0 / 255.0],
            backdrop: [0.0, 0.0, 0.0, 184.0 / 255.0],
            bare: [0.0, 0.0, 0.0, 1.0],
            mark_hide: opaque(0x111111),
            on_red: opaque(0x2a0905),
            shadow_colour: [0.095, 0.095, 0.095, 0.93],
            day: false,
            font: "Varela Round".into(),
            mono: "JetBrainsMono Nerd Font".into(),
            text_badge: 11.0,
            text_note: 12.0,
            text_label: 12.5,
            text_body: 13.5,
            text_clock: 15.0,
            text_input: 16.0,
            text_heading: 17.0,
            text_display: 48.0,
            text_cursor: 2.0,
            radius_hairline: 1.0,
            radius_dot: 1.5,
            radius_bar: 3.0,
            radius_mark: 5.0,
            radius_key: 7.0,
            radius_tile: 8.0,
            radius_chip: 9.0,
            radius_control: 10.0,
            radius_circle: 11.0,
            radius_row: 12.0,
            radius_card: 14.0,
            radius_panel: 20.0,
            space_none: 0.0,
            space_adjacent: 2.0,
            space_tighter: 3.0,
            space_tight: 4.0,
            space_compact: 5.0,
            space_snug: 6.0,
            space_small: 7.0,
            space_base: 8.0,
            space_medium: 9.0,
            space_large: 10.0,
            space_wider: 12.0,
            space_wide: 14.0,
            space_section: 16.0,
            space_gutter: 24.0,
            space_hints: 26.0,
            space_hints_column: 30.0,
            space_note_action: 34.0,
            border_none: 0.0,
            border_thin: 1.0,
            border_card: 1.5,
            border_focus: 2.0,
            border_strong: 3.0,
            tint_surface: 0.93,
            tint_surface_high: 0.84,
            tint_muted: 0.6,
            opacity_button_hover: 0.85,
            opacity_scene_tile: 0.92,
            opacity_slider_fill: 0.34,
            opacity_line: 0.28,
            opacity_line_hover: 0.55,
            opacity_ring: 0.5,
            bar_height: 40.0,
            bar_clock_x: -54.0,
            bar_clock_y: 20.0,
            tab_height: 32.0,
            tab_room: 36.0,
            tab_pad: 12.0,
            tab_radius: 10.0,
            tab_text: 14.0,
            tab_plate_alpha: 0.82,
            tab_label_alpha: 0.7,
            drop_text: 17.0,
            drop_radius: 12.0,
            drop_width: 150.0,
            drop_height: 40.0,
            overview_number_size: 18.0,
            overview_number_radius: 9.0,
            overview_number_height: 30.0,
            overview_number_width: 34.0,
            overview_number_inset: 4.0,
            overview_plate_radius: 28.0,
            overview_plate_gap: 12.0,
            overview_plate_alpha: 0.55,
            overview_name_size: 16.0,
            overview_name_gap: 14.0,
            overview_name_pad: 20.0,
            overview_border: 3.0,
            preview_fill_alpha: 0.28,
            preview_border: 2.0,
            lock_clock_at: 0.313,
            lock_clock_size: 60.0,
            lock_clock_width: 400.0,
            panel_radius: 20.0,
            curve: 16.0,
            customized: BTreeSet::new(),
        }
    }

    fn custom(&self, key: &str) -> bool {
        self.customized.contains(key)
    }

    /// Change one value by its name. Returns false if there is no such
    /// value, and leaves it alone if the value is wrong.
    pub fn set(&mut self, key: &str, value: &Value) -> Result<bool, String> {
        let colour = || {
            parse_rgba(value.as_str().unwrap_or(""))
                .ok_or_else(|| format!("{key} must look like rgba(88c0d0ff)"))
        };
        let number = |low: f64, high: f64| {
            value
                .as_f64()
                .map(|n| n.clamp(low, high))
                .ok_or_else(|| format!("{key} must be a number"))
        };
        match key {
            "on_accent" => self.on_accent = colour()?,
            "raise" => self.raise = colour()?,
            "raise2" => self.raise2 = colour()?,
            "mute" => self.mute = colour()?,
            "red" => self.red = colour()?,
            "amber" => self.amber = colour()?,
            "green" => self.green = colour()?,
            "blue" => self.blue = colour()?,
            "pink" => self.pink = colour()?,
            "teal" => self.teal = colour()?,
            "button_hover" => self.button_hover = colour()?,
            "scene_tile" => self.scene_tile = colour()?,
            "slider_fill" => self.slider_fill = colour()?,
            "line_rest" => self.line_rest = colour()?,
            "line_hover" => self.line_hover = colour()?,
            "shade" => self.shade = colour()?,
            "backdrop" => self.backdrop = colour()?,
            "bare" => self.bare = colour()?,
            "mark_hide" => self.mark_hide = colour()?,
            "on_red" => self.on_red = colour()?,
            "shadow_colour" => self.shadow_colour = colour()?,
            "day" => {
                self.day = value
                    .as_bool()
                    .ok_or_else(|| format!("{key} must be true or false"))?;
            }
            "font" => {
                self.font = value
                    .as_str()
                    .ok_or_else(|| format!("{key} must be a font name"))?
                    .to_owned();
            }
            "mono" => {
                self.mono = value
                    .as_str()
                    .ok_or_else(|| format!("{key} must be a font name"))?
                    .to_owned();
            }
            "text_badge" => self.text_badge = number(4.0, 200.0)?,
            "text_note" => self.text_note = number(4.0, 200.0)?,
            "text_label" => self.text_label = number(4.0, 200.0)?,
            "text_body" => self.text_body = number(4.0, 200.0)?,
            "text_clock" => self.text_clock = number(4.0, 200.0)?,
            "text_input" => self.text_input = number(4.0, 200.0)?,
            "text_heading" => self.text_heading = number(4.0, 200.0)?,
            "text_display" => self.text_display = number(4.0, 300.0)?,
            "text_cursor" => self.text_cursor = number(0.0, 20.0)?,
            "radius_hairline" => self.radius_hairline = number(0.0, 500.0)?,
            "radius_dot" => self.radius_dot = number(0.0, 500.0)?,
            "radius_bar" => self.radius_bar = number(0.0, 500.0)?,
            "radius_mark" => self.radius_mark = number(0.0, 500.0)?,
            "radius_key" => self.radius_key = number(0.0, 500.0)?,
            "radius_tile" => self.radius_tile = number(0.0, 500.0)?,
            "radius_chip" => self.radius_chip = number(0.0, 500.0)?,
            "radius_control" => self.radius_control = number(0.0, 500.0)?,
            "radius_circle" => self.radius_circle = number(0.0, 500.0)?,
            "radius_row" => self.radius_row = number(0.0, 500.0)?,
            "radius_card" => self.radius_card = number(0.0, 500.0)?,
            "radius_panel" => self.radius_panel = number(0.0, 500.0)?,
            "space_none" => self.space_none = number(0.0, 500.0)?,
            "space_adjacent" => self.space_adjacent = number(0.0, 500.0)?,
            "space_tighter" => self.space_tighter = number(0.0, 500.0)?,
            "space_tight" => self.space_tight = number(0.0, 500.0)?,
            "space_compact" => self.space_compact = number(0.0, 500.0)?,
            "space_snug" => self.space_snug = number(0.0, 500.0)?,
            "space_small" => self.space_small = number(0.0, 500.0)?,
            "space_base" => self.space_base = number(0.0, 500.0)?,
            "space_medium" => self.space_medium = number(0.0, 500.0)?,
            "space_large" => self.space_large = number(0.0, 500.0)?,
            "space_wider" => self.space_wider = number(0.0, 500.0)?,
            "space_wide" => self.space_wide = number(0.0, 500.0)?,
            "space_section" => self.space_section = number(0.0, 500.0)?,
            "space_gutter" => self.space_gutter = number(0.0, 500.0)?,
            "space_hints" => self.space_hints = number(0.0, 500.0)?,
            "space_hints_column" => self.space_hints_column = number(0.0, 500.0)?,
            "space_note_action" => self.space_note_action = number(0.0, 500.0)?,
            "border_none" => self.border_none = number(0.0, 500.0)?,
            "border_thin" => self.border_thin = number(0.0, 500.0)?,
            "border_card" => self.border_card = number(0.0, 500.0)?,
            "border_focus" => self.border_focus = number(0.0, 500.0)?,
            "border_strong" => self.border_strong = number(0.0, 500.0)?,
            "tint_surface" => self.tint_surface = number(0.0, 1.0)?,
            "tint_surface_high" => self.tint_surface_high = number(0.0, 1.0)?,
            "tint_muted" => self.tint_muted = number(0.0, 1.0)?,
            "opacity_button_hover" => self.opacity_button_hover = number(0.0, 1.0)?,
            "opacity_scene_tile" => self.opacity_scene_tile = number(0.0, 1.0)?,
            "opacity_slider_fill" => self.opacity_slider_fill = number(0.0, 1.0)?,
            "opacity_line" => self.opacity_line = number(0.0, 1.0)?,
            "opacity_line_hover" => self.opacity_line_hover = number(0.0, 1.0)?,
            "opacity_ring" => self.opacity_ring = number(0.0, 1.0)?,
            "bar_height" => self.bar_height = number(16.0, 300.0)?,
            "bar_clock_x" => self.bar_clock_x = number(-10000.0, 10000.0)?,
            "bar_clock_y" => self.bar_clock_y = number(-10000.0, 10000.0)?,
            "tab_height" => self.tab_height = number(0.0, 300.0)?,
            "tab_room" => self.tab_room = number(0.0, 300.0)?,
            "tab_pad" => self.tab_pad = number(0.0, 500.0)?,
            "tab_radius" => self.tab_radius = number(0.0, 500.0)?,
            "tab_text" => self.tab_text = number(4.0, 200.0)?,
            "tab_plate_alpha" => self.tab_plate_alpha = number(0.0, 1.0)?,
            "tab_label_alpha" => self.tab_label_alpha = number(0.0, 1.0)?,
            "drop_text" => self.drop_text = number(4.0, 200.0)?,
            "drop_radius" => self.drop_radius = number(0.0, 500.0)?,
            "drop_width" => self.drop_width = number(0.0, 2000.0)?,
            "drop_height" => self.drop_height = number(0.0, 2000.0)?,
            "overview_number_size" => self.overview_number_size = number(4.0, 200.0)?,
            "overview_number_radius" => self.overview_number_radius = number(0.0, 500.0)?,
            "overview_number_height" => self.overview_number_height = number(0.0, 500.0)?,
            "overview_number_width" => self.overview_number_width = number(0.0, 500.0)?,
            "overview_number_inset" => self.overview_number_inset = number(0.0, 500.0)?,
            "overview_plate_radius" => self.overview_plate_radius = number(0.0, 500.0)?,
            "overview_plate_gap" => self.overview_plate_gap = number(0.0, 500.0)?,
            "overview_plate_alpha" => self.overview_plate_alpha = number(0.0, 1.0)?,
            "overview_name_size" => self.overview_name_size = number(4.0, 200.0)?,
            "overview_name_gap" => self.overview_name_gap = number(0.0, 500.0)?,
            "overview_name_pad" => self.overview_name_pad = number(0.0, 500.0)?,
            "overview_border" => self.overview_border = number(0.0, 500.0)?,
            "preview_fill_alpha" => self.preview_fill_alpha = number(0.0, 1.0)?,
            "preview_border" => self.preview_border = number(0.0, 500.0)?,
            "lock_clock_at" => self.lock_clock_at = number(0.0, 1.0)?,
            "lock_clock_size" => self.lock_clock_size = number(4.0, 300.0)?,
            "lock_clock_width" => self.lock_clock_width = number(0.0, 3000.0)?,
            "panel_radius" => self.panel_radius = number(0.0, 500.0)?,
            "curve" => self.curve = number(0.0, 500.0)?,
            _ => return Ok(false),
        }
        if let Some(name) = CUSTOM_ROLES.iter().copied().find(|n| *n == key) {
            self.customized.insert(name);
        }
        Ok(true)
    }

    /// Every value, by the name `set` takes.
    pub fn all(&self) -> Map<String, Value> {
        let mut all = Map::new();
        all.insert("on_accent".into(), json!(rgba(self.on_accent)));
        all.insert("raise".into(), json!(rgba(self.raise)));
        all.insert("raise2".into(), json!(rgba(self.raise2)));
        all.insert("mute".into(), json!(rgba(self.mute)));
        all.insert("red".into(), json!(rgba(self.red)));
        all.insert("amber".into(), json!(rgba(self.amber)));
        all.insert("green".into(), json!(rgba(self.green)));
        all.insert("blue".into(), json!(rgba(self.blue)));
        all.insert("pink".into(), json!(rgba(self.pink)));
        all.insert("teal".into(), json!(rgba(self.teal)));
        all.insert("button_hover".into(), json!(rgba(self.button_hover)));
        all.insert("scene_tile".into(), json!(rgba(self.scene_tile)));
        all.insert("slider_fill".into(), json!(rgba(self.slider_fill)));
        all.insert("line_rest".into(), json!(rgba(self.line_rest)));
        all.insert("line_hover".into(), json!(rgba(self.line_hover)));
        all.insert("shade".into(), json!(rgba(self.shade)));
        all.insert("backdrop".into(), json!(rgba(self.backdrop)));
        all.insert("bare".into(), json!(rgba(self.bare)));
        all.insert("mark_hide".into(), json!(rgba(self.mark_hide)));
        all.insert("on_red".into(), json!(rgba(self.on_red)));
        all.insert("shadow_colour".into(), json!(rgba(self.shadow_colour)));
        all.insert("day".into(), json!(self.day));
        all.insert("font".into(), json!(self.font));
        all.insert("mono".into(), json!(self.mono));
        all.insert("text_badge".into(), json!(self.text_badge));
        all.insert("text_note".into(), json!(self.text_note));
        all.insert("text_label".into(), json!(self.text_label));
        all.insert("text_body".into(), json!(self.text_body));
        all.insert("text_clock".into(), json!(self.text_clock));
        all.insert("text_input".into(), json!(self.text_input));
        all.insert("text_heading".into(), json!(self.text_heading));
        all.insert("text_display".into(), json!(self.text_display));
        all.insert("text_cursor".into(), json!(self.text_cursor));
        all.insert("radius_hairline".into(), json!(self.radius_hairline));
        all.insert("radius_dot".into(), json!(self.radius_dot));
        all.insert("radius_bar".into(), json!(self.radius_bar));
        all.insert("radius_mark".into(), json!(self.radius_mark));
        all.insert("radius_key".into(), json!(self.radius_key));
        all.insert("radius_tile".into(), json!(self.radius_tile));
        all.insert("radius_chip".into(), json!(self.radius_chip));
        all.insert("radius_control".into(), json!(self.radius_control));
        all.insert("radius_circle".into(), json!(self.radius_circle));
        all.insert("radius_row".into(), json!(self.radius_row));
        all.insert("radius_card".into(), json!(self.radius_card));
        all.insert("radius_panel".into(), json!(self.radius_panel));
        all.insert("space_none".into(), json!(self.space_none));
        all.insert("space_adjacent".into(), json!(self.space_adjacent));
        all.insert("space_tighter".into(), json!(self.space_tighter));
        all.insert("space_tight".into(), json!(self.space_tight));
        all.insert("space_compact".into(), json!(self.space_compact));
        all.insert("space_snug".into(), json!(self.space_snug));
        all.insert("space_small".into(), json!(self.space_small));
        all.insert("space_base".into(), json!(self.space_base));
        all.insert("space_medium".into(), json!(self.space_medium));
        all.insert("space_large".into(), json!(self.space_large));
        all.insert("space_wider".into(), json!(self.space_wider));
        all.insert("space_wide".into(), json!(self.space_wide));
        all.insert("space_section".into(), json!(self.space_section));
        all.insert("space_gutter".into(), json!(self.space_gutter));
        all.insert("space_hints".into(), json!(self.space_hints));
        all.insert("space_hints_column".into(), json!(self.space_hints_column));
        all.insert("space_note_action".into(), json!(self.space_note_action));
        all.insert("border_none".into(), json!(self.border_none));
        all.insert("border_thin".into(), json!(self.border_thin));
        all.insert("border_card".into(), json!(self.border_card));
        all.insert("border_focus".into(), json!(self.border_focus));
        all.insert("border_strong".into(), json!(self.border_strong));
        all.insert("tint_surface".into(), json!(self.tint_surface));
        all.insert("tint_surface_high".into(), json!(self.tint_surface_high));
        all.insert("tint_muted".into(), json!(self.tint_muted));
        all.insert(
            "opacity_button_hover".into(),
            json!(self.opacity_button_hover),
        );
        all.insert("opacity_scene_tile".into(), json!(self.opacity_scene_tile));
        all.insert(
            "opacity_slider_fill".into(),
            json!(self.opacity_slider_fill),
        );
        all.insert("opacity_line".into(), json!(self.opacity_line));
        all.insert("opacity_line_hover".into(), json!(self.opacity_line_hover));
        all.insert("opacity_ring".into(), json!(self.opacity_ring));
        all.insert("bar_height".into(), json!(self.bar_height));
        all.insert("bar_clock_x".into(), json!(self.bar_clock_x));
        all.insert("bar_clock_y".into(), json!(self.bar_clock_y));
        all.insert("tab_height".into(), json!(self.tab_height));
        all.insert("tab_room".into(), json!(self.tab_room));
        all.insert("tab_pad".into(), json!(self.tab_pad));
        all.insert("tab_radius".into(), json!(self.tab_radius));
        all.insert("tab_text".into(), json!(self.tab_text));
        all.insert("tab_plate_alpha".into(), json!(self.tab_plate_alpha));
        all.insert("tab_label_alpha".into(), json!(self.tab_label_alpha));
        all.insert("drop_text".into(), json!(self.drop_text));
        all.insert("drop_radius".into(), json!(self.drop_radius));
        all.insert("drop_width".into(), json!(self.drop_width));
        all.insert("drop_height".into(), json!(self.drop_height));
        all.insert(
            "overview_number_size".into(),
            json!(self.overview_number_size),
        );
        all.insert(
            "overview_number_radius".into(),
            json!(self.overview_number_radius),
        );
        all.insert(
            "overview_number_height".into(),
            json!(self.overview_number_height),
        );
        all.insert(
            "overview_number_width".into(),
            json!(self.overview_number_width),
        );
        all.insert(
            "overview_number_inset".into(),
            json!(self.overview_number_inset),
        );
        all.insert(
            "overview_plate_radius".into(),
            json!(self.overview_plate_radius),
        );
        all.insert("overview_plate_gap".into(), json!(self.overview_plate_gap));
        all.insert(
            "overview_plate_alpha".into(),
            json!(self.overview_plate_alpha),
        );
        all.insert("overview_name_size".into(), json!(self.overview_name_size));
        all.insert("overview_name_gap".into(), json!(self.overview_name_gap));
        all.insert("overview_name_pad".into(), json!(self.overview_name_pad));
        all.insert("overview_border".into(), json!(self.overview_border));
        all.insert("preview_fill_alpha".into(), json!(self.preview_fill_alpha));
        all.insert("preview_border".into(), json!(self.preview_border));
        all.insert("lock_clock_at".into(), json!(self.lock_clock_at));
        all.insert("lock_clock_size".into(), json!(self.lock_clock_size));
        all.insert("lock_clock_width".into(), json!(self.lock_clock_width));
        all.insert("panel_radius".into(), json!(self.panel_radius));
        all.insert("curve".into(), json!(self.curve));
        all
    }
}

const CUSTOM_ROLES: [&str; 16] = [
    "on_accent",
    "raise",
    "raise2",
    "mute",
    "red",
    "amber",
    "green",
    "blue",
    "pink",
    "teal",
    "button_hover",
    "scene_tile",
    "slider_fill",
    "line_rest",
    "line_hover",
    "day",
];

impl Theme {
    /// Recompute every role that follows from the base colours and opacities,
    /// unless that role itself was set.
    pub(crate) fn sync(&mut self, panel: [f32; 4], text: [f32; 4], accent: [f32; 4]) {
        let (bg, fg, accent) = (quantize(panel), quantize(text), quantize(accent));
        if !self.custom("day") {
            self.day = is_light(bg);
        }
        if !self.custom("on_accent") {
            self.on_accent = if 0.3 * accent[0] + 0.59 * accent[1] + 0.11 * accent[2] > 0.45 {
                [0.024, 0.125, 0.106, 1.0]
            } else {
                [1.0; 4]
            };
        }
        if !self.custom("raise") {
            self.raise = mix(bg, accent, self.tint_surface);
        }
        if !self.custom("raise2") {
            self.raise2 = mix(bg, accent, self.tint_surface_high);
        }
        if !self.custom("mute") {
            self.mute = mix(fg, bg, self.tint_muted);
        }
        let day = self.day;
        let roles: [(&str, [f32; 4], [f32; 4]); 6] = [
            ("red", opaque(0xb3261e), opaque(0xff8674)),
            ("amber", opaque(0x7a4e00), opaque(0xf0c36a)),
            ("green", opaque(0x1f6b35), opaque(0x8fd694)),
            ("blue", opaque(0x1f5fa8), opaque(0x8ab8f0)),
            ("pink", opaque(0xa03672), opaque(0xf0a3cf)),
            ("teal", opaque(0x0f6a66), opaque(0x7fd6d0)),
        ];
        for (name, light, dark) in roles {
            if !self.custom(name) {
                let value = if day { light } else { dark };
                match name {
                    "red" => self.red = value,
                    "amber" => self.amber = value,
                    "green" => self.green = value,
                    "blue" => self.blue = value,
                    "pink" => self.pink = value,
                    _ => self.teal = value,
                }
            }
        }
        let raise2 = quantize(self.raise2);
        let raise = quantize(self.raise);
        if !self.custom("button_hover") {
            self.button_hover = mix(raise2, fg, self.opacity_button_hover);
        }
        if !self.custom("scene_tile") {
            self.scene_tile = mix(raise2, fg, self.opacity_scene_tile);
        }
        if !self.custom("slider_fill") {
            self.slider_fill = mix(accent, raise, self.opacity_slider_fill);
        }
        if !self.custom("line_rest") {
            self.line_rest = with_alpha(accent, self.opacity_line);
        }
        if !self.custom("line_hover") {
            self.line_hover = with_alpha(accent, self.opacity_line_hover);
        }
    }
}

/// Read one theme file under `dir/themes`, following `extends` so a theme
/// can build on another. Returns the merged settings; anything left out keeps
/// its default. Errors name the file and what is wrong with it.
pub fn load_theme(dir: &Path, name: &str) -> Result<Map<String, Value>, String> {
    let mut visiting = Vec::new();
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    collect_theme(
        &dir.join("themes"),
        name,
        &mut visiting,
        &mut seen,
        &mut chain,
    )?;
    let mut merged = Map::new();
    for map in chain {
        merged.extend(map);
    }
    Ok(merged)
}

fn collect_theme(
    themes: &Path,
    name: &str,
    visiting: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    chain: &mut Vec<Map<String, Value>>,
) -> Result<(), String> {
    if visiting.iter().any(|n| n == name) {
        let mut loop_names = visiting.clone();
        loop_names.push(name.to_owned());
        return Err(format!("theme loop: {}", loop_names.join(" -> ")));
    }
    if seen.contains(name) {
        return Ok(());
    }
    let name = name.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' '))
    {
        return Err(format!("bad theme name {name:?}"));
    }
    let path: PathBuf = themes.join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let root: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let root = root
        .as_object()
        .ok_or_else(|| format!("{}: a theme must be an object", path.display()))?;
    visiting.push(name.to_owned());
    if let Some(extends) = root.get("extends") {
        let parents: Vec<&str> = match extends {
            Value::String(parent) => vec![parent.as_str()],
            Value::Array(list) => list
                .iter()
                .map(|v| {
                    v.as_str()
                        .ok_or_else(|| format!("{}: extends must name themes", path.display()))
                })
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(format!(
                    "{}: extends must be a theme name or a list of names",
                    path.display()
                ));
            }
        };
        for parent in parents {
            collect_theme(themes, parent, visiting, seen, chain)?;
        }
    }
    visiting.pop();
    seen.insert(name.to_owned());
    let mut flat = Map::new();
    flatten_theme("", root, &mut flat);
    chain.push(flat);
    Ok(())
}

fn flatten_theme(prefix: &str, object: &Map<String, Value>, out: &mut Map<String, Value>) {
    for (key, value) in object {
        if key == "extends" {
            continue;
        }
        let full = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}_{key}")
        };
        if let Value::Object(inner) = value
            && full != "spring"
            && full != "monitor_overrides"
        {
            flatten_theme(&full, inner, out);
        } else {
            out.insert(full, value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("knead-theme-{}-{name}", std::process::id()));
        let themes = dir.join("themes");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::write(themes.join(format!("{name}.json")), text).unwrap();
        dir
    }

    #[test]
    fn a_theme_can_build_on_another_and_change_one_part() {
        let dir = dir_with(
            "base",
            r#"{"panel_colour":"rgba(eeeeeeff)","radius_card":12,"bar":{"height":48}}"#,
        );
        std::fs::write(
            dir.join("themes/child.json"),
            r#"{"extends":"base","radius_card":16}"#,
        )
        .unwrap();
        let merged = load_theme(&dir, "child").unwrap();
        assert_eq!(merged["panel_colour"], "rgba(eeeeeeff)");
        assert_eq!(merged["radius_card"], 16);
        assert_eq!(merged["bar_height"], 48);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_themes_are_named_and_cycles_stop() {
        let dir = dir_with("self", r#"{"extends":"self"}"#);
        let error = load_theme(&dir, "self").unwrap_err();
        assert!(error.contains("theme loop"), "{error}");
        std::fs::write(dir.join("themes/broken.json"), "{not json").unwrap();
        let error = load_theme(&dir, "broken").unwrap_err();
        assert!(error.contains("broken.json"), "{error}");
        let error = load_theme(&dir, "missing").unwrap_err();
        assert!(error.contains("missing.json"), "{error}");
        let error = load_theme(&dir, "../outside").unwrap_err();
        assert!(error.contains("bad theme name"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
