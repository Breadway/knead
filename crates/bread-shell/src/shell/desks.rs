//! Desktops that agents and scripts use: a sign in the bar for as long as there
//! is one, and a live view of it in the panel.

use std::{path::PathBuf, sync::mpsc, time::Duration};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, platform::Key};

use super::{HostOf, Shell, Tick, item, list, renew};
use crate::{Item, Message, knead, notices::Notice};

pub const WIDTH: u32 = 760;
/// The picture, without what is left free beside it.
const ACROSS: f64 = 728.0;
/// Between two looks, while something changes there and while nothing does.
const SOON: Duration = Duration::from_millis(60);
const LATER: Duration = Duration::from_millis(250);
/// A press that moves further than this is a drag.
const FAR: f64 = 6.0;

/// What was seen of a desktop. Without a picture, nothing has changed.
pub struct Seen {
    turn: u64,
    picture: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Default)]
pub struct Watched {
    name: String,
    turn: Option<u64>,
    looking: bool,
    /// Takes what the user does there, while it is the user's.
    hands: Option<mpsc::Sender<Value>>,
    pressed: Option<(f64, f64)>,
    /// The one to show when the panel opens next.
    pub wanted: String,
    at: (f64, f64),
}

fn in_desk(name: &str, ask: &Value) -> Value {
    json!({ "request": "in_desk", "name": name, "ask": ask })
}

fn look(name: &str, turn: Option<u64>, most: u32) -> Result<Seen> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("no runtime folder")?);
    let file = dir.join(format!("bread-desk-{}", std::process::id()));
    let ask = json!({ "request": "glance", "most": most, "file": file, "turn": turn });
    let said = knead::ask(&in_desk(name, &ask));
    let bytes = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    let said = said?.context("it said nothing")?;
    let number = |key: &str| said[key].as_u64();
    let picture = match (number("w"), number("h")) {
        (Some(w), Some(h)) => {
            let mut bytes = bytes?;
            // Blue comes first, and the fourth byte means nothing.
            for pixel in bytes.chunks_exact_mut(4) {
                pixel.swap(0, 2);
                pixel[3] = 255;
            }
            Some((w as u32, h as u32, bytes))
        }
        _ => None,
    };
    Ok(Seen {
        turn: number("turn").context("it did not say when")?,
        picture,
    })
}

/// Pass on what the user does, in order, without holding up the panel.
fn hands(name: String) -> mpsc::Sender<Value> {
    let (to, from) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        while let Ok(mut next) = from.recv() {
            // Only the newest place of the mouse matters.
            while next["request"] == "point"
                && let Ok(newer) = from.try_recv()
            {
                next = newer;
            }
            if let Err(error) = knead::ask(&in_desk(&name, &next)) {
                tracing::debug!("{name}: {error}");
            }
        }
    });
    to
}

/// What a key is called there, or nothing if it is only a letter.
fn key_name(text: &str) -> Option<&'static str> {
    let c = text.chars().next()?;
    [
        (Key::Return, "enter"),
        (Key::Escape, "esc"),
        (Key::Tab, "tab"),
        (Key::Backtab, "shift+tab"),
        (Key::Backspace, "backspace"),
        (Key::Delete, "delete"),
        (Key::UpArrow, "up"),
        (Key::DownArrow, "down"),
        (Key::LeftArrow, "left"),
        (Key::RightArrow, "right"),
        (Key::Home, "home"),
        (Key::End, "end"),
        (Key::PageUp, "pageup"),
        (Key::PageDown, "pagedown"),
    ]
    .into_iter()
    .find_map(|(key, name)| (char::from(key) == c).then_some(name))
}

/// Slint counts pixels, and the other way round.
fn steps(pixels: f32) -> i32 {
    let steps = (pixels.abs() / 60.0).ceil() as i32;
    if pixels > 0.0 { -steps } else { steps }
}

/// What to send for a key that was pressed with these held.
fn typed(text: &str, held: &str) -> Option<Value> {
    if let Some(name) = key_name(text) {
        let keys = if name.contains('+') {
            name.to_owned()
        } else {
            format!("{held}{name}")
        };
        return Some(json!({ "request": "press", "keys": keys }));
    }
    // Held keys by themselves, and others that nobody types.
    let private = |c: char| c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&c);
    if text.is_empty() || text.chars().any(private) {
        return None;
    }
    if held.contains("ctrl") || held.contains("alt") {
        return Some(json!({ "request": "press", "keys": format!("{held}{text}") }));
    }
    Some(json!({ "request": "type", "text": text }))
}

impl Shell {
    fn desks(&self) -> &[Value] {
        self.state["desks"].as_array().map_or(&[], Vec::as_slice)
    }

    fn desk(&self) -> Option<&Value> {
        let mut all = self.desks().iter();
        all.find(|d| d["name"] == self.watched.name.as_str())
    }

    fn desk_size(&self) -> (f64, f64) {
        let size = self.desk().map(|d| &d["size"]);
        let side = |n: usize| size.and_then(|s| s[n].as_f64()).unwrap_or(1.0).max(1.0);
        (side(0), side(1))
    }

    pub(super) fn desks_item(&self) -> Option<Item> {
        let desks = self.desks();
        if desks.is_empty() {
            return None;
        }
        let needs = desks.iter().any(|d| d["needs"].is_string());
        let held = desks.iter().all(|d| d["hold"] == "paused");
        let title = match desks.len() {
            _ if needs => "Needs you".to_owned(),
            1 => String::new(),
            n => n.to_string(),
        };
        Some(Item {
            note: "Agent desktops".into(),
            on: needs,
            ..item("desks", if held { "pause" } else { "desk" }, &title)
        })
    }

    /// The desktops are not what they were before.
    pub(super) fn desks_changed(&mut self, host: &mut HostOf, before: &Value) {
        self.show_live();
        let needed = |all: &Value, name: &Value| {
            let mut all = all.as_array().into_iter().flatten();
            let desk = all.find(|d| d["name"] == *name)?;
            desk["needs"].as_str().map(str::to_owned)
        };
        let mut asks = Vec::new();
        let mut over = Vec::new();
        for desk in before.as_array().into_iter().flatten() {
            let now = self.desks().iter().find(|d| d["name"] == desk["name"]);
            if desk["needs"].is_string()
                && now.is_none_or(|d| d["needs"] != desk["needs"])
                && let Some(name) = desk["name"].as_str()
            {
                over.push(name.to_owned());
            }
        }
        for name in over {
            self.drop_desk_notice(host, &name);
        }
        for desk in self.desks() {
            let name = &desk["name"];
            let now = desk["needs"].as_str();
            if let (Some(text), Some(name)) = (now, name.as_str())
                && needed(before, &desk["name"]).as_deref() != Some(text)
                && !(self.view == "desk" && self.watched.name == name)
            {
                asks.push((name.to_owned(), text.to_owned()));
            }
        }
        for (name, text) in asks {
            let notice = Notice {
                app: "Agent desktop".into(),
                title: format!("{name} needs you"),
                body: text,
                actions: vec![(format!("desk:{name}"), "Show".into())],
                ..Notice::default()
            };
            self.say(host, notice);
        }
        if self.view != "desk" {
            return;
        }
        if self.desk().is_none() {
            self.watched = Watched::default();
            if self.desks().is_empty() {
                return self.close(host);
            }
            self.watch_desk("");
        }
        self.refresh(host);
    }

    /// The question was seen or answered, so nothing has to point to it.
    pub(super) fn drop_desk_notice(&mut self, host: &mut HostOf, name: &str) {
        let key = format!("desk:{name}");
        let all = self.notices.iter().chain(&self.showing);
        let about = |n: &&Notice| n.actions.iter().any(|(k, _)| *k == key);
        let mut ids: Vec<u32> = all.filter(about).map(|n| n.id).collect();
        ids.dedup();
        for id in ids {
            self.forget(host, id, 3);
        }
    }

    pub(super) fn watched_desk(&self) -> String {
        self.watched.name.clone()
    }

    /// Show this one, or the one that most needs the user.
    pub(super) fn watch_desk(&mut self, name: &str) {
        let desks = self.desks();
        let named = desks.iter().find(|d| d["name"] == name);
        let needs = || desks.iter().find(|d| d["needs"].is_string());
        let chosen = named.or_else(needs).or_else(|| desks.first());
        let name = chosen.and_then(|d| d["name"].as_str()).unwrap_or("");
        let name = name.to_owned();
        if self.watched.name != name {
            self.give_back();
            self.watched.name = name;
            self.panel.set_desk_picture(Image::default());
        }
        self.watched.turn = None;
        self.look_at_desk();
    }

    /// Ask for a picture, unless one is on its way.
    pub(super) fn look_at_desk(&mut self) {
        if self.watched.looking || self.watched.name.is_empty() {
            return;
        }
        self.watched.looking = true;
        let (name, turn) = (self.watched.name.clone(), self.watched.turn);
        let screens = self.state["screens"].as_array().into_iter().flatten();
        let here = screens.clone().find(|s| s["active"] == true);
        let scale = here.and_then(|s| s["scale"].as_f64()).unwrap_or(1.0);
        let (w, h) = self.desk_size();
        let most = (ACROSS * scale * (h / w).max(1.0)).round() as u32;
        self.to.job(move || {
            let seen = look(&name, turn, most).map_err(|e| e.to_string());
            Message::Desk(name, seen)
        });
    }

    pub(super) fn desk_seen(&mut self, host: &mut HostOf, name: &str, seen: Result<Seen, String>) {
        self.watched.looking = false;
        if self.view != "desk" {
            return;
        }
        if name != self.watched.name {
            return self.look_at_desk();
        }
        let mut wait = LATER;
        match seen {
            Ok(seen) => {
                self.watched.turn = Some(seen.turn);
                if let Some((w, h, bytes)) = seen.picture {
                    let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&bytes, w, h);
                    self.panel.set_desk_picture(Image::from_rgba8(pixels));
                    wait = SOON;
                }
            }
            Err(error) => tracing::debug!("{name}: {error}"),
        }
        host.later(wait, Message::Tick(Tick::Desk));
    }

    pub(super) fn fill_desk(&mut self) {
        let Some(desk) = self.desk().cloned() else {
            return;
        };
        let (w, h) = self.desk_size();
        let hold = desk["hold"].as_str().unwrap_or("");
        let taken = hold == "taken";
        let name = self.watched.name.clone();
        self.panel.set_desk_name(name.as_str().into());
        self.panel.set_desk_note(
            match hold {
                "taken" => "You have taken over. It waits until you give it back",
                "paused" => "Paused",
                _ => "In use",
            }
            .into(),
        );
        self.panel.set_desk_shape((h / w) as f32);
        self.panel.set_desk_taken(taken);
        self.panel
            .set_desk_needs(desk["needs"].as_str().unwrap_or("").into());
        let others: Vec<Item> = match self.desks() {
            [_] => Vec::new(),
            all => all
                .iter()
                .filter_map(|d| d["name"].as_str())
                .map(|other| Item {
                    on: other == name,
                    ..item(format!("desk-watch:{other}"), "", other)
                })
                .collect(),
        };
        self.panel.set_desk_others(list(others));
        let mut buttons = Vec::new();
        if taken {
            buttons.push(Item {
                on: true,
                ..item("desk-go", "", "Give it back")
            });
        } else {
            buttons.push(if hold == "paused" {
                item("desk-go", "play", "Resume")
            } else {
                item("desk-pause", "pause", "Pause")
            });
            buttons.push(item("desk-take", "", "Take over"));
        }
        buttons.push(item("desk-full", "", "Full screen"));
        let sure = self.armed == "desk-stop";
        buttons.push(item(
            "desk-stop",
            "x",
            if sure {
                "Really close everything in it?"
            } else {
                "Stop"
            },
        ));
        self.panel
            .set_desk_buttons(renew(self.panel.get_desk_buttons(), buttons));
    }

    fn tell_desk(&self, request: &Value) {
        if let Err(error) = knead::ask(request) {
            tracing::warn!("{}: {error}", self.watched.name);
        }
    }

    /// It must not wait for a user who has gone.
    pub(super) fn give_back(&mut self) {
        if self.watched.hands.take().is_some() {
            let name = &self.watched.name;
            self.tell_desk(&json!({ "request": "hold_desk", "name": name, "hold": null }));
        }
        self.watched.pressed = None;
    }

    pub(super) fn desk_act(&mut self, host: &mut HostOf, verb: &str, rest: &str) {
        let name = self.watched.name.clone();
        let hold = |how: Value| json!({ "request": "hold_desk", "name": name, "hold": how });
        match verb {
            "desk-watch" => {
                self.watch_desk(rest);
                self.drop_desk_notice(host, rest);
            }
            "desk-pause" => self.tell_desk(&hold("paused".into())),
            "desk-take" => {
                self.tell_desk(&hold("taken".into()));
                self.watched.hands = Some(hands(name));
            }
            "desk-full" => {
                // Knead has it held from here on.
                self.watched.hands = None;
                self.close(host);
                return self.tell_desk(&json!({ "request": "visit_desk", "name": name }));
            }
            "desk-go" => {
                self.watched.hands = None;
                self.tell_desk(&hold(Value::Null));
            }
            "desk-yes" | "desk-no" => self.tell_desk(&json!({
                "request": "answer_desk", "name": name, "yes": verb == "desk-yes",
            })),
            "desk-stop" if self.armed != verb => {
                verb.clone_into(&mut self.armed);
                host.later(Duration::from_secs(3), Message::Tick(Tick::Disarm));
            }
            "desk-stop" => {
                self.armed.clear();
                self.watched.hands = None;
                self.tell_desk(&json!({ "request": "close_desk", "name": name }));
            }
            _ => {}
        }
        self.refresh(host);
    }

    fn hand(&self, what: Value) {
        if let Some(hands) = &self.watched.hands {
            let _ = hands.send(what);
        }
    }

    /// The mouse did something on the picture. `x` and `y` are parts of it.
    pub(super) fn desk_at(&mut self, what: &str, x: f32, y: f32) {
        let (w, h) = self.desk_size();
        let on = |part: f32, side: f64| (f64::from(part) * side).clamp(0.0, side - 1.0).round();
        if what == "desk-wheel" {
            let (right, down) = (x, y);
            let (x, y) = self.watched.at;
            self.hand(json!({ "request": "scroll", "x": x, "y": y,
                "right": steps(right), "down": steps(down) }));
            return;
        }
        let at = (on(x, w), on(y, h));
        self.watched.at = at;
        match what {
            "desk-move" if self.watched.pressed.is_none() => {
                self.hand(json!({ "request": "point", "x": at.0, "y": at.1 }));
            }
            "desk-down" => self.watched.pressed = Some(at),
            "desk-up" => {
                let Some(from) = self.watched.pressed.take() else {
                    return;
                };
                if (at.0 - from.0).hypot(at.1 - from.1) > FAR {
                    self.hand(json!({ "request": "drag", "from": from, "to": at }));
                } else {
                    self.hand(json!({ "request": "click", "x": from.0, "y": from.1 }));
                }
            }
            "desk-right" => {
                self.hand(json!({ "request": "click", "x": at.0, "y": at.1, "button": "right" }))
            }
            _ => {}
        }
    }

    /// `what` says which keys are held, such as `ctrl+`.
    pub(super) fn desk_key(&self, what: &str, text: &str) {
        if let Some(request) = typed(text, what) {
            self.hand(request);
        }
    }

    /// Returns whether Escape was for the desktop.
    pub(super) fn desk_escape(&self) -> bool {
        let ours = self.view == "desk" && self.watched.hands.is_some();
        if ours {
            self.hand(json!({ "request": "press", "keys": "esc" }));
        }
        ours
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_go_on_as_they_were_pressed() {
        let key = |k: Key| String::from(char::from(k));
        let press = |keys: &str| Some(json!({ "request": "press", "keys": keys }));
        assert_eq!(typed(&key(Key::Return), ""), press("enter"));
        assert_eq!(typed(&key(Key::LeftArrow), "ctrl+"), press("ctrl+left"));
        assert_eq!(typed(&key(Key::Backtab), "shift+"), press("shift+tab"));
        assert_eq!(typed("s", "ctrl+"), press("ctrl+s"));
        assert_eq!(
            typed("É", "shift+"),
            Some(json!({ "request": "type", "text": "É" }))
        );
        assert_eq!(typed(&key(Key::Shift), "shift+"), None);
        assert_eq!(typed(&key(Key::F5), ""), None);
    }

    #[test]
    fn a_wheel_turns_the_same_way_there() {
        assert_eq!((steps(60.0), steps(-60.0), steps(0.0)), (-1, 1, 0));
        assert_eq!(steps(-5.0), 1, "a little still counts");
    }
}
