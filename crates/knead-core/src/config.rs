//! Reads the JSON files BOS Settings already writes. A bad entry is skipped
//! and reported; it never takes the rest of the file down with it.

use crate::{action::Action, spring::SpringConfig};
use serde::Deserialize;
use serde_json::Value;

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

#[derive(Debug, Clone, PartialEq)]
pub struct Bind {
    pub mods: Mods,
    pub trigger: Trigger,
    pub action: Action,
    pub repeat: bool,
}

#[derive(Deserialize)]
struct RawBind {
    key: String,
    mods: Option<Vec<String>>,
    #[serde(default)]
    options: RawOptions,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize, Default)]
struct RawOptions {
    #[serde(default)]
    repeating: bool,
}

/// Returns the usable binds, and a message for each entry that was skipped.
pub fn parse_binds(text: &str) -> anyhow::Result<(Vec<Bind>, Vec<String>)> {
    let root: Value = serde_json::from_str(text)?;
    let default_mods: Vec<String> = match root.get("default_mods") {
        Some(Value::String(one)) => vec![one.clone()],
        Some(list @ Value::Array(_)) => serde_json::from_value(list.clone())?,
        _ => vec!["SUPER".into()],
    };
    let empty = Vec::new();
    let entries = root
        .get("bindings")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let (mut binds, mut skipped) = (Vec::new(), Vec::new());
    for (index, entry) in entries.iter().enumerate() {
        let parsed = RawBind::deserialize(entry)
            .map_err(|e| e.to_string())
            .and_then(|raw| {
                Ok(Bind {
                    mods: Mods::parse(raw.mods.as_deref().unwrap_or(&default_mods))?,
                    trigger: match raw.key.as_str() {
                        "" => return Err("no key".into()),
                        "mouse_up" => Trigger::WheelUp,
                        "mouse_down" => Trigger::WheelDown,
                        key => match key.strip_prefix("mouse:") {
                            Some(code) => Trigger::Button(
                                code.parse().map_err(|_| format!("bad button {key}"))?,
                            ),
                            None => Trigger::Key(key.into()),
                        },
                    },
                    repeat: raw.options.repeating,
                    action: raw.action,
                })
            });
        match parsed {
            Ok(bind) => binds.push(bind),
            Err(why) => skipped.push(format!("bind {}: {why}", index + 1)),
        }
    }
    Ok((binds, skipped))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub gap_in: f64,
    pub gap_out: f64,
    pub border: f64,
    pub active_border: [f32; 4],
    pub inactive_border: [f32; 4],
    pub rounding: f64,
    pub shadow: Option<Shadow>,
    pub blur: Option<Blur>,
    pub spring: SpringConfig,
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
        Self {
            gap_in: 5.0,
            gap_out: 10.0,
            border: 2.0,
            active_border: [0.43, 0.88, 0.78, 1.0],
            inactive_border: [0.15, 0.2, 0.22, 1.0],
            rounding: 8.0,
            shadow: Some(Shadow {
                range: 12.0,
                power: 3.0,
            }),
            blur: Some(Blur {
                size: 6.0,
                passes: 2,
            }),
            spring: SpringConfig::default(),
        }
    }
}

/// Reads `settings.json`. Missing or wrong values keep their default.
pub fn parse_look(text: &str) -> anyhow::Result<Look> {
    let root: Value = serde_json::from_str(text)?;
    let mut look = Look::default();
    let number = |key: &str, max: f64| {
        root.get(key)
            .and_then(Value::as_f64)
            .map(|n| n.clamp(0.0, max))
    };
    let on = |key: &str| root.get(key).and_then(Value::as_bool).unwrap_or(true);
    let colour = |key: &str| root.get(key).and_then(Value::as_str).and_then(parse_rgba);
    look.gap_in = number("gaps_in", 200.0).unwrap_or(look.gap_in);
    look.gap_out = number("gaps_out", 200.0).unwrap_or(look.gap_out);
    look.border = number("border_size", 50.0).unwrap_or(look.border).round();
    look.active_border = colour("active_border").unwrap_or(look.active_border);
    look.inactive_border = colour("inactive_border").unwrap_or(look.inactive_border);
    look.rounding = number("rounding", 100.0).unwrap_or(look.rounding);
    look.shadow = look
        .shadow
        .filter(|_| on("shadow_enabled"))
        .map(|s| Shadow {
            range: number("shadow_range", 100.0).unwrap_or(s.range),
            power: number("shadow_render_power", 4.0)
                .unwrap_or(s.power)
                .max(1.0),
        });
    look.blur = look.blur.filter(|_| on("blur_enabled")).map(|b| Blur {
        size: number("blur_size", 20.0).unwrap_or(b.size),
        passes: number("blur_passes", 5.0).map_or(b.passes, |n| n as usize),
    });
    // Zero means none.
    look.shadow = look.shadow.filter(|s| s.range > 0.0);
    look.blur = look.blur.filter(|b| b.size > 0.0 && b.passes > 0);
    Ok(look)
}

/// Hyprland's `rgba(rrggbbaa)`, as premultiplied floats.
fn parse_rgba(text: &str) -> Option<[f32; 4]> {
    let hex = text.trim().strip_prefix("rgba(")?.strip_suffix(')')?;
    if hex.len() != 8 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    let [r, g, b, a] = n.to_be_bytes().map(|c| f32::from(c) / 255.0);
    Some([r * a, g * a, b * a, a])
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
        let look = parse_look(
            r#"{"gaps_in":0,"gaps_out":-4,"border_size":"thick","active_border":"rgba(88c0d0ff)","inactive_border":"blue"}"#,
        )
        .unwrap();
        assert_eq!((look.gap_in, look.gap_out), (0.0, 0.0));
        assert_eq!(look.border, Look::default().border);
        assert_eq!(look.active_border[3], 1.0);
        assert!((look.active_border[0] - 0x88 as f32 / 255.0).abs() < 1e-6);
        assert_eq!(look.inactive_border, Look::default().inactive_border);
        assert_eq!(look.blur, Look::default().blur);
    }

    #[test]
    fn effects_can_be_changed_and_turned_off() {
        let look = parse_look(
            r#"{"rounding":0,"shadow_range":8,"shadow_render_power":9,"blur_enabled":false}"#,
        )
        .unwrap();
        assert_eq!(look.rounding, 0.0);
        assert_eq!(
            look.shadow,
            Some(Shadow {
                range: 8.0,
                power: 4.0
            })
        );
        assert_eq!(look.blur, None);
        assert_eq!(parse_look(r#"{"blur_passes":0}"#).unwrap().blur, None);
    }
}
