//! Rules for how certain windows open and look, from `rules.json` or Lua.

use regex_lite::Regex;
use serde_json::{Map, Value};

use crate::action::WorkspaceRef;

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
                "workspace",
                "opacity",
                "blur",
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
        ruling.size = match entry.get("size") {
            None => None,
            Some(size) => {
                let sides = size.as_array().map(Vec::as_slice);
                let side = |v: &Value| v.as_f64().filter(|n| (1.0..=16384.0).contains(n));
                match sides {
                    Some([w, h]) => side(w).zip(side(h)),
                    _ => None,
                }
                .ok_or("size must be a width and a height")?
                .into()
            }
        };
        ruling.opacity = match entry.get("opacity") {
            None => None,
            Some(value) => {
                let part = value.as_f64().filter(|n| (0.0..=1.0).contains(n));
                Some(part.ok_or("opacity must be from 0 to 1")?)
            }
        };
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

    pub fn about(&self, window: &About) -> Ruling {
        let mut all = Ruling::default();
        for rule in self.0.iter().filter(|r| r.fits(window)) {
            let new = rule.ruling.clone();
            all.float = new.float.or(all.float);
            all.size = new.size.or(all.size);
            all.workspace = new.workspace.or(all.workspace);
            all.opacity = new.opacity.or(all.opacity);
            all.blur = new.blur.or(all.blur);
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
            (r#"{ "app": "a", "pin": true }"#, "pin"),
            (r#"{ "layer": "a", "float": true }"#, "float"),
            (r#"{ "app": "a", "size": [1] }"#, "size"),
            (r#"{ "app": "a", "opacity": 7 }"#, "opacity"),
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
