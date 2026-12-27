//! Rules for how certain windows open and look, from `rules.json` or Lua.

use regex_lite::Regex;
use serde_json::{Map, Value};

use crate::{action::WorkspaceRef, world::Beside};

/// What is known about a window when it opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    pub app: String,
    pub title: String,
    pub dialog: bool,
    pub x11: bool,
}

/// What the rules say about one window. Nothing where they do not say.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ruling {
    pub float: Option<bool>,
    /// The size of the app, if it floats.
    pub size: Option<(f64, f64)>,
    pub workspace: Option<WorkspaceRef>,
    pub opacity: Option<f64>,
    pub blur: Option<bool>,
    /// On every workspace, above the rest.
    pub pin: Option<bool>,
    pub focus: Option<bool>,
    /// Which side has a strip for it. `true` is the right.
    pub side: Option<bool>,
    /// From the corner of the screen. Below 0 is from the other side.
    pub position: Option<(f64, f64)>,
    pub border: Option<f64>,
    pub rounding: Option<f64>,
    pub shadow: Option<bool>,
}

impl Ruling {
    /// Only what floats can be pinned, or have a strip at the side.
    pub fn floats(&self) -> Option<bool> {
        let held = self.side.map(|_| true).or(self.pin.filter(|pin| *pin));
        self.float.or(held)
    }

    /// The strip it gets, shaped like `size`, or like a phone without one.
    pub fn beside(&self) -> Option<Beside> {
        let right = self.side?;
        let shape = self.size.map_or(0.45, |(w, h)| w / h);
        Some(Beside { right, shape })
    }
}

#[derive(Debug, Clone)]
struct Pattern(Regex);

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

/// Which windows, or which bars and panels of other programs.
#[derive(Debug, Clone, PartialEq)]
enum Which {
    Window {
        app: Option<Pattern>,
        title: Option<Pattern>,
        dialog: Option<bool>,
        x11: Option<bool>,
    },
    Layer(Pattern),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    which: Which,
    ruling: Ruling,
}

/// The later one wins where two of them disagree.
#[derive(Debug, Clone, Default)]
pub struct Rules(Vec<Rule>);

/// What BOS has Hyprland do for its own windows.
const USUAL: &str = r#"[
    { "app": "com\\.breadway\\.breadhelp", "float": true, "size": [1040, 680] },
    { "app": "bos-netsetup", "float": true, "size": [700, 560] }
]"#;

impl Rule {
    pub fn parse(entry: &Map<String, Value>) -> Result<Self, String> {
        // The whole name has to match, as in Hyprland.
        let pattern = |key: &str| -> Result<Option<Pattern>, String> {
            let Some(value) = entry.get(key) else {
                return Ok(None);
            };
            let text = value
                .as_str()
                .ok_or_else(|| format!("{key} must be text"))?;
            let whole = Regex::new(&format!("^(?:{text})$"));
            whole
                .map(|r| Some(Pattern(r)))
                .map_err(|why| format!("{key}: {why}"))
        };
        let on = |key: &str| match entry.get(key) {
            None => Ok(None),
            Some(Value::Bool(on)) => Ok(Some(*on)),
            Some(_) => Err(format!("{key} must be true or false")),
        };
        let (mut ruling, layer) = (Ruling::default(), pattern("layer")?);
        let known: &[&str] = if layer.is_some() {
            &["layer", "blur"]
        } else {
            &[
                "app",
                "title",
                "type",
                "x11",
                "float",
                "size",
                "position",
                "workspace",
                "pin",
                "side",
                "focus",
                "opacity",
                "blur",
                "border_size",
                "rounding",
                "shadow",
            ]
        };
        if let Some(key) = entry.keys().find(|k| !known.contains(&k.as_str())) {
            let known = known.join(", ");
            return Err(format!(
                "{key} is not part of a rule like this: use {known}"
            ));
        }
        ruling.blur = on("blur")?;
        ruling.float = on("float")?;
        let pair = |key: &str, least: f64| -> Result<Option<(f64, f64)>, String> {
            let Some(value) = entry.get(key) else {
                return Ok(None);
            };
            let side = |v: &Value| v.as_f64().filter(|n| (least..=16384.0).contains(n));
            let both = match value.as_array().map(Vec::as_slice) {
                Some([a, b]) => side(a).zip(side(b)),
                _ => None,
            };
            both.map(Some)
                .ok_or_else(|| format!("{key} must be a list of two numbers"))
        };
        let number = |key: &str, most: f64| match entry.get(key) {
            None => Ok(None),
            Some(value) => {
                let read = value.as_f64().filter(|n| (0.0..=most).contains(n));
                read.map(Some)
                    .ok_or_else(|| format!("{key} must be from 0 to {most}"))
            }
        };
        ruling.size = pair("size", 1.0)?;
        ruling.position = pair("position", -16384.0)?;
        ruling.pin = on("pin")?;
        ruling.side = match entry.get("side").map(Value::as_str) {
            None => None,
            Some(Some("right")) => Some(true),
            Some(Some("left")) => Some(false),
            Some(_) => return Err("side must be left or right".into()),
        };
        ruling.focus = on("focus")?;
        ruling.shadow = on("shadow")?;
        ruling.border = number("border_size", 50.0)?.map(f64::round);
        ruling.rounding = number("rounding", 200.0)?;
        ruling.opacity = number("opacity", 1.0)?;
        ruling.workspace = match entry.get("workspace") {
            None => None,
            Some(to) => match serde_json::from_value(to.clone()) {
                Ok(WorkspaceRef::Relative(_)) => {
                    return Err("workspace must be a number or a name".into());
                }
                Ok(to) => Some(to),
                Err(_) => return Err("workspace must be a number or a name".into()),
            },
        };
        if ruling == Ruling::default() {
            return Err("it does not say what to do".into());
        }
        if let Some(name) = layer {
            let which = Which::Layer(name);
            return Ok(Self { which, ruling });
        }
        let dialog = match entry.get("type").map(Value::as_str) {
            None => None,
            Some(Some("dialog")) => Some(true),
            Some(Some("normal")) => Some(false),
            Some(_) => return Err("type must be dialog or normal".into()),
        };
        let (app, title, x11) = (pattern("app")?, pattern("title")?, on("x11")?);
        if app.is_none() && title.is_none() && dialog.is_none() && x11.is_none() {
            return Err("it does not say for which windows: use app, title, type or x11".into());
        }
        let which = Which::Window {
            app,
            title,
            dialog,
            x11,
        };
        Ok(Self { which, ruling })
    }

    fn fits(&self, about: &About) -> bool {
        let Which::Window {
            app,
            title,
            dialog,
            x11,
        } = &self.which
        else {
            return false;
        };
        let says = |pattern: &Option<Pattern>, text: &str| {
            pattern.as_ref().is_none_or(|p| p.0.is_match(text))
        };
        says(app, &about.app)
            && says(title, &about.title)
            && dialog.is_none_or(|d| d == about.dialog)
            && x11.is_none_or(|x| x == about.x11)
    }
}

impl Rules {
    /// The ones for BOS's own windows.
    pub fn usual() -> Self {
        Self::parse(USUAL).unwrap_or_default()
    }

    /// A list of rules, or what is wrong with one of them.
    pub fn parse(text: &str) -> Result<Self, String> {
        let all: Vec<Map<String, Value>> =
            serde_json::from_str(text).map_err(|e| format!("it must be a list of rules: {e}"))?;
        let all = all
            .iter()
            .enumerate()
            .map(|(n, entry)| Rule::parse(entry).map_err(|why| format!("rule {}: {why}", n + 1)));
        all.collect::<Result<_, _>>().map(Self)
    }

    pub fn add(&mut self, rule: Rule) {
        self.0.push(rule);
    }

    pub fn extend(&mut self, more: Self) {
        self.0.extend(more.0);
    }

    /// The named workspaces that windows are sent to, in the order of the rules.
    pub fn places(&self) -> Vec<String> {
        let mut all = Vec::new();
        for rule in &self.0 {
            if let Some(WorkspaceRef::Named(name)) = &rule.ruling.workspace
                && !all.contains(name)
            {
                all.push(name.clone());
            }
        }
        all
    }

    pub fn about(&self, window: &About) -> Ruling {
        let mut all = Ruling::default();
        for rule in self.0.iter().filter(|r| r.fits(window)) {
            let new = rule.ruling.clone();
            all.float = new.float.or(all.float);
            all.size = new.size.or(all.size);
            all.workspace = new.workspace.or(all.workspace);
            all.opacity = new.opacity.or(all.opacity);
            all.blur = new.blur.or(all.blur);
            all.pin = new.pin.or(all.pin);
            all.side = new.side.or(all.side);
            all.focus = new.focus.or(all.focus);
            all.position = new.position.or(all.position);
            all.border = new.border.or(all.border);
            all.rounding = new.rounding.or(all.rounding);
            all.shadow = new.shadow.or(all.shadow);
        }
        all
    }

    /// Whether to blur what is behind a bar or panel of another program.
    pub fn blurs_layer(&self, name: &str) -> bool {
        let mut fitting = self.0.iter().rev().filter_map(|rule| match &rule.which {
            Which::Layer(pattern) if pattern.0.is_match(name) => rule.ruling.blur,
            _ => None,
        });
        fitting.next().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, title: &str) -> About {
        About {
            app: app.into(),
            title: title.into(),
            ..About::default()
        }
    }

    #[test]
    fn later_rules_win_value_by_value() {
        let rules = Rules::parse(
            r#"[{ "app": "mpv|vlc", "float": true, "opacity": 0.5 },
                { "app": "mpv", "title": ".*film.*", "opacity": 1, "workspace": "Video" },
                { "type": "dialog", "blur": false }]"#,
        )
        .unwrap();
        let film = rules.about(&window("mpv", "a film here"));
        assert_eq!((film.float, film.opacity), (Some(true), Some(1.0)));
        assert_eq!(film.workspace, Some(WorkspaceRef::Named("Video".into())));
        assert_eq!(rules.about(&window("vlc", "film")).opacity, Some(0.5));
        // The whole name counts, not a part of it.
        assert_eq!(rules.about(&window("mpv2", "")), Ruling::default());
        let mut dialog = window("other", "");
        dialog.dialog = true;
        assert_eq!(rules.about(&dialog).blur, Some(false));
    }

    #[test]
    fn a_pinned_window_floats() {
        let rule = r#"[{ "app": "a", "pin": true, "focus": false, "position": [-20, 0],
            "border_size": 0, "rounding": 0, "shadow": false }]"#;
        let all = Rules::parse(rule).unwrap().about(&window("a", ""));
        assert_eq!((all.floats(), all.focus), (Some(true), Some(false)));
        assert_eq!((all.position, all.border), (Some((-20.0, 0.0)), Some(0.0)));
        assert_eq!((all.rounding, all.shadow), (Some(0.0), Some(false)));
    }

    #[test]
    fn a_window_at_the_side_floats_in_its_own_shape() {
        let rule = r#"[{ "app": "a", "side": "right", "size": [1080, 2400] }]"#;
        let all = Rules::parse(rule).unwrap().about(&window("a", ""));
        assert_eq!(all.floats(), Some(true));
        let strip = all.beside().unwrap();
        assert_eq!((strip.right, strip.shape), (true, 0.45));
    }

    #[test]
    fn places_are_in_the_order_of_the_rules() {
        let rules = r#"[{ "app": "a", "workspace": "Web" }, { "app": "b", "workspace": 3 },
            { "app": "c", "workspace": "Games" }, { "app": "d", "workspace": "Web" }]"#;
        assert_eq!(Rules::parse(rules).unwrap().places(), ["Web", "Games"]);
    }

    #[test]
    fn layers_have_rules_of_their_own() {
        let rules =
            r#"[{ "layer": "way.*", "blur": true }, { "layer": "waybar-2", "blur": false }]"#;
        let rules = Rules::parse(rules).unwrap();
        assert!(rules.blurs_layer("waybar") && !rules.blurs_layer("waybar-2"));
        assert!(!rules.blurs_layer("dock"));
        assert_eq!(rules.about(&window("waybar", "")), Ruling::default());
    }

    #[test]
    fn mistakes_are_named() {
        for (rule, why) in [
            (r#"{ "app": "(", "float": true }"#, "app"),
            (r#"{ "float": true }"#, "which windows"),
            (r#"{ "app": "a" }"#, "what to do"),
            (r#"{ "app": "a", "glue": true }"#, "glue"),
            (r#"{ "layer": "a", "float": true }"#, "float"),
            (r#"{ "app": "a", "size": [1] }"#, "size"),
            (r#"{ "app": "a", "opacity": 7 }"#, "opacity"),
            (r#"{ "app": "a", "side": "top" }"#, "side"),
            (r#"{ "app": "a", "position": ["left", 2] }"#, "position"),
            (r#"{ "app": "a", "border_size": -1 }"#, "border_size"),
            (r#"{ "app": "a", "workspace": "e+1" }"#, "workspace"),
            (r#"{ "type": "popup", "float": true }"#, "type"),
        ] {
            let text = format!(r#"[{{ "app": "ok", "float": true }}, {rule}]"#);
            let error = Rules::parse(&text).unwrap_err();
            assert!(error.contains("rule 2") && error.contains(why), "{error}");
        }
    }

    #[test]
    fn bos_has_its_own() {
        let help = Rules::usual().about(&window("com.breadway.breadhelp", ""));
        assert_eq!((help.float, help.size), (Some(true), Some((1040.0, 680.0))));
        let net = Rules::usual().about(&window("bos-netsetup", ""));
        assert_eq!(net.size, Some((700.0, 560.0)));
    }
}
