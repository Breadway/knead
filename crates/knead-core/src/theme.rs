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

use serde_json::{Map, Value};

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

/// How bright a colour looks, from 0 to 1.
fn brightness(colour: [f32; 4]) -> f64 {
    let [r, g, b, _] = unpremultiply(colour).map(f64::from);
    let line = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * line(r) + 0.7152 * line(g) + 0.0722 * line(b)
}

pub(crate) fn contrast(a: [f32; 4], b: [f32; 4]) -> f64 {
    let (a, b) = (brightness(a), brightness(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `colour`, made lighter or darker until it can be read on `behind`.
pub(crate) fn readable(colour: [f32; 4], behind: [f32; 4], least: f64) -> [f32; 4] {
    if contrast(colour, behind) >= least {
        return colour;
    }
    let ends = [[1.0; 4], [0.0, 0.0, 0.0, 1.0]];
    let far = if contrast(ends[0], behind) > contrast(ends[1], behind) {
        ends[0]
    } else {
        ends[1]
    };
    let steps = (1..20).map(|i| mix(far, colour, f64::from(i) / 20.0));
    let mut good = steps.filter(|c| contrast(*c, behind) >= least);
    good.next().unwrap_or(far)
}

fn opaque(hex: u32) -> [f32; 4] {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        1.0,
    ]
}

/// Makes [`Theme`] from the one list of its values, so that a value cannot be
/// held without also being read, set and told.
macro_rules! theme {
    (
        follow { $($role:ident;)* }
        colours { $($colour:ident: $paint:expr;)* }
        numbers { $($number:ident: $default:expr, $least:expr, $most:expr;)* }
    ) => {
        #[derive(Debug, Clone, PartialEq)]
        pub struct Theme {
            $(pub $role: [f32; 4],)*
            $(pub $colour: [f32; 4],)*
            /// Dark letters on a light background.
            pub day: bool,
            pub font: String,
            pub mono: String,
            $(pub $number: f64,)*
            /// Set on purpose, so they no longer follow the main colours.
            own: BTreeSet<&'static str>,
        }

        impl Default for Theme {
            fn default() -> Self {
                Self {
                    $($role: [0.0; 4],)*
                    $($colour: $paint,)*
                    day: false,
                    font: "Varela Round".into(),
                    mono: "JetBrainsMono Nerd Font".into(),
                    $($number: $default,)*
                    own: BTreeSet::new(),
                }
            }
        }

        impl Theme {
            /// Change one value by its name. Returns false if there is no such
            /// value, and leaves it alone if the value is wrong.
            pub fn set(&mut self, key: &str, value: &Value) -> Result<bool, String> {
                let colour = || {
                    let read = value.as_str().and_then(parse_rgba);
                    read.ok_or_else(|| format!("{key} must look like rgba(88c0d0ff)"))
                };
                let number = |least: f64, most: f64| {
                    let read = value.as_f64().map(|n| n.clamp(least, most));
                    read.ok_or_else(|| format!("{key} must be a number"))
                };
                let font = || {
                    let read = value.as_str().filter(|n| !n.trim().is_empty());
                    let read = read.map(ToOwned::to_owned);
                    read.ok_or_else(|| format!("{key} must be the name of a font"))
                };
                match key {
                    $(stringify!($role) => {
                        self.$role = colour()?;
                        self.own.insert(stringify!($role));
                    })*
                    $(stringify!($colour) => self.$colour = colour()?,)*
                    "day" => {
                        let read = value.as_bool();
                        self.day = read.ok_or("day must be true or false")?;
                        self.own.insert("day");
                    }
                    "font" => self.font = font()?,
                    "mono" => self.mono = font()?,
                    $(stringify!($number) => self.$number = number($least, $most)?,)*
                    _ => return Ok(false),
                }
                Ok(true)
            }

            /// Every value, by the name `set` takes.
            pub fn all(&self) -> Map<String, Value> {
                let mut all = Map::new();
                $(all.insert(stringify!($role).into(), rgba(self.$role).into());)*
                $(all.insert(stringify!($colour).into(), rgba(self.$colour).into());)*
                all.insert("day".into(), self.day.into());
                all.insert("font".into(), self.font.clone().into());
                all.insert("mono".into(), self.mono.clone().into());
                $(all.insert(stringify!($number).into(), self.$number.into());)*
                all
            }
        }
    };
}

theme! {
    // These follow the main colours until they are set themselves.
    follow {
        on_accent;
        raise;
        raise2;
        mute;
        red;
        amber;
        green;
        blue;
        pink;
        teal;
        button_hover;
        scene_tile;
        slider_fill;
        line_rest;
        line_hover;
    }
    colours {
        shade: [0.0, 0.0, 0.0, 115.0 / 255.0];
        backdrop: [0.0, 0.0, 0.0, 184.0 / 255.0];
        bare: [0.0, 0.0, 0.0, 1.0];
        mark_hide: opaque(0x111111);
        on_red: opaque(0x2a0905);
        shadow_colour: [0.095, 0.095, 0.095, 0.93];
    }
    // The default, and the least and most it can be.
    numbers {
        text_badge: 11.0, 4.0, 200.0;
        text_note: 12.0, 4.0, 200.0;
        text_label: 12.5, 4.0, 200.0;
        text_body: 13.5, 4.0, 200.0;
        text_clock: 15.0, 4.0, 200.0;
        text_input: 16.0, 4.0, 200.0;
        text_heading: 17.0, 4.0, 200.0;
        text_display: 48.0, 4.0, 300.0;
        text_cursor: 2.0, 0.0, 20.0;
        radius_hairline: 1.0, 0.0, 500.0;
        radius_dot: 1.5, 0.0, 500.0;
        radius_bar: 3.0, 0.0, 500.0;
        radius_mark: 5.0, 0.0, 500.0;
        radius_key: 7.0, 0.0, 500.0;
        radius_tile: 8.0, 0.0, 500.0;
        radius_chip: 9.0, 0.0, 500.0;
        radius_control: 10.0, 0.0, 500.0;
        radius_circle: 11.0, 0.0, 500.0;
        radius_row: 12.0, 0.0, 500.0;
        radius_card: 14.0, 0.0, 500.0;
        radius_panel: 20.0, 0.0, 500.0;
        space_none: 0.0, 0.0, 500.0;
        space_adjacent: 2.0, 0.0, 500.0;
        space_tighter: 3.0, 0.0, 500.0;
        space_tight: 4.0, 0.0, 500.0;
        space_compact: 5.0, 0.0, 500.0;
        space_snug: 6.0, 0.0, 500.0;
        space_small: 7.0, 0.0, 500.0;
        space_base: 8.0, 0.0, 500.0;
        space_medium: 9.0, 0.0, 500.0;
        space_large: 10.0, 0.0, 500.0;
        space_wider: 12.0, 0.0, 500.0;
        space_wide: 14.0, 0.0, 500.0;
        space_section: 16.0, 0.0, 500.0;
        space_gutter: 24.0, 0.0, 500.0;
        space_hints: 26.0, 0.0, 500.0;
        space_hints_column: 30.0, 0.0, 500.0;
        space_note_action: 34.0, 0.0, 500.0;
        border_none: 0.0, 0.0, 500.0;
        border_thin: 1.0, 0.0, 500.0;
        border_card: 1.5, 0.0, 500.0;
        border_focus: 2.0, 0.0, 500.0;
        border_strong: 3.0, 0.0, 500.0;
        tint_surface: 0.93, 0.0, 1.0;
        tint_surface_high: 0.84, 0.0, 1.0;
        tint_muted: 0.6, 0.0, 1.0;
        opacity_button_hover: 0.85, 0.0, 1.0;
        opacity_scene_tile: 0.92, 0.0, 1.0;
        opacity_slider_fill: 0.34, 0.0, 1.0;
        opacity_line: 0.28, 0.0, 1.0;
        opacity_line_hover: 0.55, 0.0, 1.0;
        opacity_ring: 0.5, 0.0, 1.0;
        bar_height: 40.0, 30.0, 300.0;
        bar_width: 56.0, 30.0, 300.0;
        tab_height: 32.0, 0.0, 300.0;
        tab_room: 36.0, 0.0, 300.0;
        tab_pad: 12.0, 0.0, 500.0;
        tab_radius: 10.0, 0.0, 500.0;
        tab_text: 14.0, 4.0, 200.0;
        tab_plate_alpha: 0.82, 0.0, 1.0;
        tab_label_alpha: 0.7, 0.0, 1.0;
        drop_text: 17.0, 4.0, 200.0;
        drop_radius: 12.0, 0.0, 500.0;
        drop_width: 150.0, 0.0, 2000.0;
        drop_height: 40.0, 0.0, 2000.0;
        overview_number_size: 18.0, 4.0, 200.0;
        overview_number_radius: 9.0, 0.0, 500.0;
        overview_number_height: 30.0, 0.0, 500.0;
        overview_number_width: 34.0, 0.0, 500.0;
        overview_number_inset: 4.0, 0.0, 500.0;
        overview_plate_radius: 28.0, 0.0, 500.0;
        overview_plate_gap: 12.0, 0.0, 500.0;
        overview_plate_alpha: 0.55, 0.0, 1.0;
        overview_name_size: 16.0, 4.0, 200.0;
        overview_name_gap: 14.0, 0.0, 500.0;
        overview_name_pad: 20.0, 0.0, 500.0;
        overview_border: 3.0, 0.0, 500.0;
        preview_fill_alpha: 0.28, 0.0, 1.0;
        preview_border: 2.0, 0.0, 500.0;
        // With these it is where breadlock has its clock.
        lock_clock_at: 0.408, 0.0, 1.0;
        lock_clock_size: 142.0, 4.0, 300.0;
        lock_clock_spacing: -0.0166, -0.5, 0.5;
        lock_clock_width: 600.0, 0.0, 3000.0;
        panel_radius: 20.0, 0.0, 500.0;
        curve: 16.0, 0.0, 500.0;
        // How much text stands out from what is behind it, as the web's
        // accessibility rules count it. 1 leaves every colour alone.
        contrast: 4.5, 1.0, 21.0;
        // The least room a press is taken in, however small the thing looks.
        touch_target: 36.0, 0.0, 200.0;
        // The keyboard on the screen.
        keyboard_height: 340.0, 120.0, 1200.0;
        keyboard_gap: 6.0, 0.0, 40.0;
        keyboard_radius: 10.0, 0.0, 500.0;
        keyboard_text: 20.0, 4.0, 200.0;
        size_button: 34.0, 16.0, 200.0;
        size_button_small: 28.0, 16.0, 200.0;
        size_row: 42.0, 16.0, 300.0;
        size_field: 46.0, 16.0, 300.0;
        size_tile: 54.0, 16.0, 300.0;
        size_bar_item: 30.0, 16.0, 300.0;
        icon_line: 2.0, 0.25, 8.0;
        // 0 is what the environment says.
        pointer_size: 0.0, 0.0, 256.0;
        sound_volume: 1.0, 0.0, 1.0;
    }
}

impl Theme {
    /// Recompute every role that follows from the base colours and opacities,
    /// unless that role itself was set.
    pub(crate) fn sync(&mut self, panel: [f32; 4], text: [f32; 4], accent: [f32; 4]) {
        let (bg, fg, accent) = (quantize(panel), quantize(text), quantize(accent));
        let least = self.contrast;
        if !self.own.contains("day") {
            self.day = is_light(bg);
        }
        if !self.own.contains("on_accent") {
            self.on_accent = if 0.3 * accent[0] + 0.59 * accent[1] + 0.11 * accent[2] > 0.45 {
                [0.024, 0.125, 0.106, 1.0]
            } else {
                [1.0; 4]
            };
            self.on_accent = readable(self.on_accent, accent, least);
        }
        if !self.own.contains("raise") {
            self.raise = mix(bg, accent, self.tint_surface);
        }
        if !self.own.contains("raise2") {
            self.raise2 = mix(bg, accent, self.tint_surface_high);
        }
        if !self.own.contains("mute") {
            self.mute = readable(mix(fg, bg, self.tint_muted), bg, least);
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
            if !self.own.contains(name) {
                let value = readable(if day { light } else { dark }, bg, least);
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
        if !self.own.contains("button_hover") {
            self.button_hover = mix(raise2, fg, self.opacity_button_hover);
        }
        if !self.own.contains("scene_tile") {
            self.scene_tile = mix(raise2, fg, self.opacity_scene_tile);
        }
        if !self.own.contains("slider_fill") {
            self.slider_fill = mix(accent, raise, self.opacity_slider_fill);
        }
        if !self.own.contains("line_rest") {
            self.line_rest = with_alpha(accent, self.opacity_line);
        }
        if !self.own.contains("line_hover") {
            self.line_hover = with_alpha(accent, self.opacity_line_hover);
        }
    }
}

/// Read one theme file under `dir/themes`, following `extends` so a theme
/// can build on another. Returns the merged settings; anything left out keeps
/// its default. What is under `light` or `dark` counts for that side only.
/// Errors name the file and what is wrong with it.
pub fn load_theme(dir: &Path, name: &str, day: bool) -> Result<Map<String, Value>, String> {
    let mut visiting = Vec::new();
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    collect_theme(
        &dir.join("themes"),
        name,
        day,
        &mut visiting,
        &mut seen,
        &mut chain,
    )?;
    let mut merged: Map<String, Value> = Map::new();
    for map in chain {
        lay_over(&mut merged, map);
    }
    Ok(merged)
}

/// Tables add to the ones below, value by value. All else takes their place.
fn lay_over(under: &mut Map<String, Value>, over: Map<String, Value>) {
    for (key, value) in over {
        match (under.get_mut(&key), value) {
            (Some(Value::Object(old)), Value::Object(new)) => lay_over(old, new),
            (_, value) => {
                under.insert(key, value);
            }
        }
    }
}

fn collect_theme(
    themes: &Path,
    name: &str,
    day: bool,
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
            collect_theme(themes, parent, day, visiting, seen, chain)?;
        }
    }
    visiting.pop();
    seen.insert(name.to_owned());
    let mut flat = Map::new();
    flatten_theme("", root, &mut flat);
    let sides = [false, true].map(|day| flat.remove(if day { "light" } else { "dark" }));
    chain.push(flat);
    for (of_day, side) in [false, true].into_iter().zip(sides) {
        match side {
            None => {}
            Some(Value::Object(side)) => {
                let mut flat = Map::new();
                flatten_theme("", &side, &mut flat);
                if of_day == day {
                    chain.push(flat);
                }
            }
            Some(_) => {
                return Err(format!("{}: light and dark must be tables", path.display()));
            }
        }
    }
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
            && !["parts", "light", "dark", "sounds", "glyphs"].contains(&full.as_str())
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
        let merged = load_theme(&dir, "child", false).unwrap();
        assert_eq!(merged["panel_colour"], "rgba(eeeeeeff)");
        assert_eq!(merged["radius_card"], 16);
        assert_eq!(merged["bar_height"], 48);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_theme_can_have_two_sides() {
        let dir = dir_with(
            "both",
            r#"{"radius":{"card":3},"light":{"radius":{"card":4},"parts":{"bar":{"text_body":9}}},
                "dark":{"text_body":20},"parts":{"bar":{"radius_card":1}}}"#,
        );
        let child = r#"{"extends":"both","radius_card":7}"#;
        std::fs::write(dir.join("themes/child.json"), child).unwrap();
        let (light, dark) = (
            load_theme(&dir, "both", true),
            load_theme(&dir, "both", false),
        );
        let (light, dark) = (light.unwrap(), dark.unwrap());
        assert_eq!(
            (&light["radius_card"], light.get("text_body")),
            (&4.into(), None)
        );
        assert_eq!(light["parts"]["bar"].as_object().unwrap().len(), 2);
        assert_eq!(
            (&dark["radius_card"], &dark["text_body"]),
            (&3.into(), &20.into())
        );
        let child = load_theme(&dir, "child", true).unwrap();
        assert_eq!(child["radius_card"], 7, "the child comes after both sides");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn text_can_always_be_read() {
        let (dark, grey) = (opaque(0x0b1013), opaque(0x333333));
        assert!(contrast(readable(grey, dark, 4.5), dark) >= 4.5);
        assert_eq!(readable(grey, dark, 1.0), grey);
        assert!(contrast(readable(grey, opaque(0x777777), 4.5), opaque(0x777777)) >= 4.0);
    }

    #[test]
    fn bad_themes_are_named_and_cycles_stop() {
        let dir = dir_with("self", r#"{"extends":"self"}"#);
        let error = load_theme(&dir, "self", false).unwrap_err();
        assert!(error.contains("theme loop"), "{error}");
        std::fs::write(dir.join("themes/broken.json"), "{not json").unwrap();
        let error = load_theme(&dir, "broken", false).unwrap_err();
        assert!(error.contains("broken.json"), "{error}");
        let error = load_theme(&dir, "missing", false).unwrap_err();
        assert!(error.contains("missing.json"), "{error}");
        let error = load_theme(&dir, "../outside", false).unwrap_err();
        assert!(error.contains("bad theme name"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
