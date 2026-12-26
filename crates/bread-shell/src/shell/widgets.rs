//! Widgets that breadd's Lua modules put in the bar, and long commands
//! running in a terminal.

use std::{path::Path, time::Instant};

use serde_json::{Value, json};

use super::{HostOf, Shell, clock, item, list, picture};
use crate::{Item, Part, Widget, WidgetRow, breadd, notices::Notice};

/// A command shorter than this gets no notification when it ends.
const WORTH_SAYING: u64 = 10;
/// Programs that build things, and what has to follow for it to count.
const BUILDERS: [(&str, &[&str]); 12] = [
    (
        "cargo",
        &[
            "build", "b", "test", "t", "check", "clippy", "install", "run", "r",
        ],
    ),
    ("make", &[]),
    ("ninja", &[]),
    ("meson", &["compile", "test"]),
    ("cmake", &["--build"]),
    ("makepkg", &[]),
    ("npm", &["run", "install", "ci", "test"]),
    ("pnpm", &["run", "install", "build", "test"]),
    ("go", &["build", "test", "install"]),
    ("gradle", &[]),
    ("./gradlew", &[]),
    ("docker", &["build", "compose"]),
];

pub struct Build {
    /// The program and the word after it. The rest may be private.
    name: String,
    command: String,
    since: Instant,
    /// The window that had focus when it began.
    window: Option<u64>,
}

/// What to call a command, if it is one worth showing.
fn builds(command: &str) -> Option<String> {
    let mut words = command.split_whitespace();
    let mut first = words.next()?;
    while first == "sudo" || first == "time" || (first.contains('=') && !first.starts_with('=')) {
        first = words.next()?;
    }
    let (_, verbs) = BUILDERS.iter().find(|(name, _)| *name == first)?;
    if verbs.is_empty() {
        return Some(first.to_owned());
    }
    let verb = words.next().filter(|w| verbs.contains(w))?;
    Some(format!("{first} {verb}"))
}

/// Rows of parts, whatever the shape of the tree they came from.
fn rows(node: &Value, act: &Value, load: &mut dyn FnMut(&str) -> slint::Image) -> Vec<Vec<Part>> {
    let act = Some(&node["on_click"])
        .filter(|a| !a.is_null())
        .unwrap_or(act);
    let style = |name: &str| node["style"][name].as_str().unwrap_or("").to_owned();
    let dim = node["class"] == "dim";
    let base = || Part {
        act: if act.is_null() {
            "".into()
        } else {
            act.to_string().into()
        },
        tint: if dim {
            "dim".into()
        } else {
            style("color").into()
        },
        size: match style("size").as_str() {
            "xs" => 10.0,
            "sm" => 12.0,
            "lg" => 16.0,
            "xl" => 20.0,
            _ => 13.5,
        },
        value: -1.0,
        ..Part::default()
    };
    match node["type"].as_str() {
        Some("label") => vec![vec![Part {
            text: node["text"].as_str().unwrap_or("").into(),
            ..base()
        }]],
        Some("icon") => vec![vec![Part {
            icon: node["name"].as_str().unwrap_or("").to_lowercase().into(),
            picture: node["path"].as_str().map(&mut *load).unwrap_or_default(),
            ..base()
        }]],
        Some("progress") => vec![vec![Part {
            value: node["value"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32,
            ..base()
        }]],
        Some("box") => {
            let children = node["children"].as_array().into_iter().flatten();
            let inside = children.map(|child| rows(child, act, load));
            if node["orientation"] == "vertical" {
                inside.flatten().collect()
            } else {
                // Side by side, line by line.
                let mut out: Vec<Vec<Part>> = Vec::new();
                for child in inside {
                    for (i, row) in child.into_iter().enumerate() {
                        if out.len() <= i {
                            out.push(Vec::new());
                        }
                        out[i].extend(row);
                    }
                }
                out
            }
        }
        _ => Vec::new(),
    }
}

impl Shell {
    pub(super) fn use_widgets(&mut self, host: &mut HostOf, mut all: Vec<Value>) {
        all.retain(|w| w["visible"] != false);
        all.sort_by_key(|w| w["order"].as_i64().unwrap_or(0));
        let mut load = |path: &str| picture(Path::new(path), 32).unwrap_or_default();
        let mut placed = |place: &str| {
            let here = all.iter().filter(|w| w["placement"] == place);
            let made = here.map(|w| {
                let rows = rows(&w["root"], &Value::Null, &mut load);
                let rows = rows
                    .into_iter()
                    .map(|parts| WidgetRow { parts: list(parts) });
                let text = |name: &str| w[name].as_str().unwrap_or("").to_owned();
                Widget {
                    id: text("id").into(),
                    label: text("tooltip").replace('\n', ", ").into(),
                    rows: list(rows.collect()),
                }
            });
            list(made.collect())
        };
        self.bar.set_by_spaces(placed("right_of_workspaces"));
        self.bar.set_before_clock(placed("left_of_clock"));
        self.bar.set_after_clock(placed("right_of_clock"));
        self.bar.set_by_stats(placed("left_of_stats"));
        self.panel.set_widgets(placed("tray"));
        if self.view == "control" {
            self.refresh(host);
        }
    }

    /// `rest` is the widget's id, a space, and what its module gave as
    /// `on_click`.
    pub(super) fn click_widget(&mut self, rest: &str) {
        let Some((id, act)) = rest.split_once(' ') else {
            return;
        };
        let act: Value = serde_json::from_str(act).unwrap_or_default();
        let data = json!({ "widget_id": id, "action": act });
        // The name breadbar uses, so modules work with either.
        std::thread::spawn(move || breadd::tell("bar", "bread.bar.widget_clicked", &data));
    }

    // Long commands

    pub(super) fn command_started(&mut self, host: &mut HostOf, command: &str) {
        let Some(name) = builds(command) else {
            return;
        };
        let spaces = self.state["workspaces"].as_array().into_iter().flatten();
        let mut windows = spaces.flat_map(|s| s["windows"].as_array().into_iter().flatten());
        let window = windows
            .find(|w| w["focused"] == true)
            .and_then(|w| w["id"].as_u64());
        self.build = Some(Build {
            name,
            command: command.to_owned(),
            since: Instant::now(),
            window,
        });
        self.tick(host);
    }

    pub(super) fn command_finished(&mut self, host: &mut HostOf, command: &str, code: i64) {
        let Some(build) = self.build.take_if(|b| b.command == command) else {
            return;
        };
        if self.view == "live" && self.live == "build" {
            self.close(host);
        }
        self.show_live();
        let took = build.since.elapsed().as_secs();
        if took < WORTH_SAYING {
            return;
        }
        // 130 means it was stopped with Ctrl+C, which needs no telling.
        let ended = match code {
            0 => "finished",
            130 => return,
            _ => "failed",
        };
        let show = build
            .window
            .map(|id| (format!("show:{id}"), "Show the terminal".into()));
        self.say(
            host,
            Notice {
                app: "Terminal".into(),
                title: format!("{} {ended}", build.name),
                body: format!("After {}", clock(took)),
                actions: show.into_iter().collect(),
                ..Notice::default()
            },
        );
    }

    /// A terminal that was closed never says that its command ended.
    pub(super) fn check_build(&mut self) {
        let open = |id: u64| !self.state["windows"][id.to_string()].is_null();
        if self
            .build
            .as_ref()
            .and_then(|b| b.window)
            .is_some_and(|id| !open(id))
        {
            self.build = None;
            self.show_live();
        }
    }

    pub(super) fn build_item(&self) -> Option<Item> {
        let build = self.build.as_ref()?;
        Some(item(
            "build",
            "term",
            &clock(build.since.elapsed().as_secs()),
        ))
    }

    pub(super) fn fill_build(&self) {
        let Some(build) = &self.build else { return };
        self.panel
            .set_live_what(format!("Running {}", build.name).into());
        self.panel
            .set_live_big(clock(build.since.elapsed().as_secs()).into());
        self.panel.set_live_part(1.0);
        let show = build.window.map(|id| Item {
            on: true,
            ..item(format!("show:{id}"), "", "Show the terminal")
        });
        self.panel
            .set_live_buttons(list(show.into_iter().collect()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_builds_are_shown_and_never_their_arguments() {
        assert_eq!(builds("cargo build --release"), Some("cargo build".into()));
        assert_eq!(
            builds("RUST_LOG=info time cargo t secret"),
            Some("cargo t".into())
        );
        assert_eq!(builds("sudo make install"), Some("make".into()));
        for other in ["", "cargo", "cargo add x", "vim Makefile", "ls", "A=1"] {
            assert_eq!(builds(other), None, "{other}");
        }
    }

    #[test]
    fn trees_become_rows() {
        let tree = json!({ "type": "box", "orientation": "vertical", "on_click": "all", "children": [
            { "type": "label", "text": "top" },
            { "type": "box", "children": [
                { "type": "icon", "name": "Cloud" },
                { "type": "label", "text": "22", "on_click": { "a": 1 } },
                { "type": "progress", "value": 7 },
            ] },
        ] });
        let rows = rows(&tree, &Value::Null, &mut |_| slint::Image::default());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0].text, "top");
        assert_eq!(rows[0][0].act, "\"all\"");
        assert_eq!(rows[1][0].icon, "cloud");
        assert_eq!(rows[1][1].act, "{\"a\":1}");
        assert_eq!(rows[1][2].value, 1.0);
    }
}
