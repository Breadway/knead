//! The keyboard on the screen. Knead draws it, so that it is there for the
//! login and lock screens too. Its keys are those of a real keyboard, with
//! what the layout in use has on them.

use std::time::Duration;

use knead_core::{Rect, spring::Spring, theme::Theme};
use knead_render::{Align, Item, Label, Panel};
use smithay::{
    backend::input::{InputTime, KeyState, TouchSlot},
    input::keyboard::{FilterResult, KeyboardSource, Keycode, Keysym},
    reexports::{calloop::timer::TimeoutAction, input::DeviceCapability},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{input_method::InputMethodSeat, text_input::TextInputSeat},
};

use crate::state::Knead;

/// Numbers are those of `linux/input-event-codes.h`.
const LETTER_A: u32 = 30;
const SHIFT: u32 = 42;
const ALTGR: u32 = 100;
const MODS: [u32; 4] = [29, SHIFT, 56, ALTGR];
/// Not a key of a real keyboard: it puts this one away.
const HIDE: u32 = 0;

/// Each row is as wide as fifteen ordinary keys.
const WIDE: f64 = 15.0;
const ROWS: [&[(u32, f64)]; 5] = [
    &[
        (41, 1.0),
        (2, 1.0),
        (3, 1.0),
        (4, 1.0),
        (5, 1.0),
        (6, 1.0),
        (7, 1.0),
        (8, 1.0),
        (9, 1.0),
        (10, 1.0),
        (11, 1.0),
        (12, 1.0),
        (13, 1.0),
        (14, 2.0),
    ],
    &[
        (15, 1.5),
        (16, 1.0),
        (17, 1.0),
        (18, 1.0),
        (19, 1.0),
        (20, 1.0),
        (21, 1.0),
        (22, 1.0),
        (23, 1.0),
        (24, 1.0),
        (25, 1.0),
        (26, 1.0),
        (27, 1.0),
        (43, 1.5),
    ],
    &[
        (1, 1.75),
        (LETTER_A, 1.0),
        (31, 1.0),
        (32, 1.0),
        (33, 1.0),
        (34, 1.0),
        (35, 1.0),
        (36, 1.0),
        (37, 1.0),
        (38, 1.0),
        (39, 1.0),
        (40, 1.0),
        (28, 2.25),
    ],
    &[
        (SHIFT, 2.0),
        (44, 1.0),
        (45, 1.0),
        (46, 1.0),
        (47, 1.0),
        (48, 1.0),
        (49, 1.0),
        (50, 1.0),
        (51, 1.0),
        (52, 1.0),
        (53, 1.0),
        (103, 1.0),
        (111, 2.0),
    ],
    &[
        (29, 1.5),
        (56, 1.25),
        (ALTGR, 1.25),
        (57, 7.0),
        (105, 1.0),
        (108, 1.0),
        (106, 1.0),
        (HIDE, 1.0),
    ],
];

fn name(code: u32) -> Option<&'static str> {
    Some(match code {
        HIDE => "Hide",
        1 => "Esc",
        14 => "Back",
        15 => "Tab",
        28 => "Enter",
        29 => "Ctrl",
        SHIFT => "Shift",
        56 => "Alt",
        57 => "",
        ALTGR => "AltGr",
        103 => "Up",
        105 => "Left",
        106 => "Right",
        108 => "Down",
        111 => "Del",
        _ => return None,
    })
}

/// Where each key is, on a screen of this size.
fn places(w: f64, h: f64, theme: &Theme) -> Vec<(u32, Rect)> {
    let gap = theme.keyboard_gap;
    let tall = height(h, theme);
    let row = (tall - gap) / ROWS.len() as f64;
    let unit = (w - gap) / WIDE;
    let mut all = Vec::new();
    for (n, keys) in ROWS.iter().enumerate() {
        let mut x = gap;
        for (code, wide) in *keys {
            let y = h - tall + gap + row * n as f64;
            all.push((*code, Rect::new(x, y, unit * wide - gap, row - gap)));
            x += unit * wide;
        }
    }
    all
}

/// Never more than half of the screen.
fn height(h: f64, theme: &Theme) -> f64 {
    theme.keyboard_height.min(h / 2.0)
}

/// What a key types with nothing, Shift or AltGr held.
#[derive(Default)]
struct Face {
    code: u32,
    levels: [String; 3],
}

impl Face {
    /// What Shift gives, if one could not guess.
    fn hint(&self) -> Option<&str> {
        let [plain, shifted, _] = &self.levels;
        (!shifted.is_empty() && plain.to_uppercase() != *shifted).then_some(shifted)
    }
}

fn written(sym: Keysym) -> String {
    if let Some(c) = sym.key_char().filter(|c| !c.is_control()) {
        return c.into();
    }
    match sym {
        Keysym::dead_acute => "´",
        Keysym::dead_grave => "`",
        Keysym::dead_circumflex => "^",
        Keysym::dead_diaeresis => "¨",
        Keysym::dead_tilde => "~",
        Keysym::dead_cedilla => "¸",
        Keysym::dead_abovering => "°",
        Keysym::dead_caron => "ˇ",
        _ => "",
    }
    .into()
}

/// A finger on a key, or the mouse.
type Who = Option<TouchSlot>;

#[derive(Clone, Copy, PartialEq)]
enum Mod {
    /// For the next key only.
    Once,
    /// Until it is tapped again.
    Kept,
}

pub struct Keys {
    /// The screen it is on, while it is shown.
    on: Option<String>,
    /// It was asked for by hand, so it does not leave by itself.
    by_hand: bool,
    /// The screen it was last on, for the way out.
    was_on: String,
    slide: Spring,
    source: KeyboardSource,
    down: Vec<(Who, u32)>,
    mods: Vec<(u32, Mod)>,
    /// A key was pressed while a finger stayed on Shift or the like.
    chord: bool,
    faces: Vec<Face>,
    /// Something was touched that may be typed in.
    asked: bool,
    /// A field in one of our own panels is ready to be typed in.
    panel: bool,
    /// One of them, or another layer, has the keyboard.
    layer: bool,
    checking: bool,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            on: None,
            by_hand: false,
            was_on: String::new(),
            slide: Spring::at(0.0, 0.001),
            source: KeyboardSource::new_auxiliary(),
            down: Vec::new(),
            mods: Vec::new(),
            chord: false,
            faces: Vec::new(),
            asked: false,
            panel: false,
            layer: false,
            checking: false,
        }
    }
}

impl Knead {
    /// It comes by itself: folded into a tablet, or no other keyboard is there.
    fn types_by_touch(&self) -> bool {
        let has = |capability| self.has_device(|d| d.has_capability(capability));
        let real = || self.has_device(|d| d.keyboard_has_key(LETTER_A) == Ok(true));
        self.world.look.touch_keyboard
            && has(DeviceCapability::Touch)
            && (self.turning.tablet || !real())
    }

    /// Apps only say what is typed in if somebody listens.
    pub fn check_typing(&mut self) {
        let on = self.types_by_touch();
        let text = self.seat.text_input().clone();
        if !on || !self.seat.input_method().has_instance() {
            text.set_compositor_input_method(on);
        }
        self.text_changed(false);
    }

    /// What is typed in may be another field now, or none. `asked` is set if
    /// that was for a touch.
    pub fn text_changed(&mut self, asked: bool) {
        self.keys.asked |= asked;
        if std::mem::replace(&mut self.keys.checking, true) {
            return;
        }
        // An app leaves one field before it goes to the next.
        let timer = self.timer(Duration::from_millis(80), |state| {
            state.keys.checking = false;
            state.settle_keys();
            TimeoutAction::Drop
        });
        self.keys.checking = timer.is_some();
    }

    fn settle_keys(&mut self) {
        let mut field = self.keys.panel && self.keys.layer || self.locked() || self.login;
        self.seat
            .text_input()
            .with_active_text_input(|_, _| field = true);
        let field = field && self.types_by_touch();
        let asked = std::mem::take(&mut self.keys.asked);
        if field && asked && self.keys.on.is_none() {
            self.show_keys(false);
        } else if !field && !self.keys.by_hand {
            self.hide_keys();
        }
    }

    /// Something else may have the keyboard now.
    pub fn keys_refocus(&mut self) {
        let layer = self.layer_focus().is_some();
        if std::mem::replace(&mut self.keys.layer, layer) && !layer {
            self.keys.panel = false;
        }
        if self.keys.panel || self.keys.on.is_some() {
            self.text_changed(self.keys.panel && self.touch.last);
        }
    }

    /// A field in the panel can be typed in, or no longer.
    pub fn panel_types(&mut self, on: bool) {
        self.keys.panel = on;
        self.text_changed(on && self.touch.last);
    }

    pub fn toggle_keys(&mut self) {
        match self.keys_shown() {
            true => self.hide_keys(),
            false => self.show_keys(true),
        }
    }

    pub fn keys_shown(&self) -> bool {
        self.keys.on.is_some()
    }

    pub fn show_keys(&mut self, by_hand: bool) {
        if self.keys.on.is_some() {
            return;
        }
        self.use_own_keys();
        self.read_faces();
        self.keys.on = Some(self.output.name());
        self.keys.was_on = self.output.name();
        self.keys.by_hand = by_hand;
        self.keys.slide.target = 1.0;
        self.layers_changed();
        self.queue_redraw();
    }

    pub fn hide_keys(&mut self) {
        let Some(on) = self.keys.on.take() else {
            return;
        };
        self.release_keys();
        self.keys.by_hand = false;
        self.keys.slide.target = 0.0;
        self.on(&on, |state| {
            state.layers_changed();
            state.queue_redraw();
        });
    }

    pub fn read_faces(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        self.keys.faces = keyboard.with_xkb_state(self, |keys| {
            let Ok(xkb) = keys.xkb().lock() else {
                return Vec::new();
            };
            let layout = xkb.active_layout().0;
            // SAFETY: the keymap does not outlive the lock on it.
            let map = unsafe { xkb.keymap() };
            let codes = ROWS.iter().flat_map(|r| r.iter().map(|k| k.0));
            let face = |code| Face {
                code,
                levels: [0, 1, 2].map(|level| {
                    let syms = map.key_get_syms_by_level(key(code), layout, level);
                    syms.first().map(|s| written(*s)).unwrap_or_default()
                }),
            };
            codes.filter(|c| name(*c).is_none()).map(face).collect()
        });
    }

    fn keys_here(&self) -> bool {
        self.keys.on.as_ref() == Some(&self.output.name()) && !self.world.overview()
    }

    /// How much of the bottom of the current screen it takes.
    pub fn keys_room(&self) -> f64 {
        if self.keys.on.as_ref() != Some(&self.output.name()) {
            return 0.0;
        }
        height(self.screen_size().h, &self.world.look.theme)
    }

    pub fn on_keys(&self, at: Point<f64, Logical>) -> bool {
        self.keys_here() && at.y >= self.screen_size().h - self.keys_room()
    }

    /// Returns whether it was for the keyboard.
    pub fn keys_down(&mut self, who: Who, at: Point<f64, Logical>, time: InputTime) -> bool {
        if !self.on_keys(at) {
            return false;
        }
        let size = self.screen_size();
        // The gaps belong to the nearest key.
        let far = |r: &Rect| {
            let x = (r.x - at.x).max(at.x - r.x - r.w).max(0.0);
            let y = (r.y - at.y).max(at.y - r.y - r.h).max(0.0);
            x.hypot(y)
        };
        let all = places(size.w, size.h, &self.world.look.theme);
        let near = all
            .iter()
            .min_by(|a, b| far(&a.1).total_cmp(&far(&b.1)))
            .map(|k| k.0);
        let Some(code) = near else {
            return true;
        };
        self.keys.down.push((who, code));
        if MODS.contains(&code) {
            self.keys.chord = false;
            let was = self.keys.mods.iter().position(|(c, _)| *c == code);
            match was.map(|i| (i, self.keys.mods[i].1)) {
                None => {
                    self.keys.mods.push((code, Mod::Once));
                    self.send_key(code, KeyState::Pressed, time);
                }
                Some((i, Mod::Once)) if code == SHIFT => self.keys.mods[i].1 = Mod::Kept,
                Some((i, _)) => {
                    self.keys.mods.swap_remove(i);
                    self.send_key(code, KeyState::Released, time);
                }
            }
        } else if code != HIDE {
            self.keys.chord = true;
            self.send_key(code, KeyState::Pressed, time);
        }
        self.queue_redraw();
        true
    }

    /// Returns whether it was on the keyboard.
    pub fn keys_up(&mut self, who: Who, time: InputTime) -> bool {
        let Some(i) = self.keys.down.iter().position(|(w, _)| *w == who) else {
            return false;
        };
        let (_, code) = self.keys.down.swap_remove(i);
        if code == HIDE {
            self.hide_keys();
        } else {
            if !MODS.contains(&code) {
                self.send_key(code, KeyState::Released, time);
            }
            if self.keys.chord {
                self.drop_mods(time);
            }
        }
        self.queue_redraw();
        true
    }

    /// Shift was for one key, unless a finger is still on it.
    fn drop_mods(&mut self, time: InputTime) {
        let down = &self.keys.down;
        let over =
            |m: &mut (u32, Mod)| m.1 == Mod::Once && !down.iter().any(|(_, code)| *code == m.0);
        let over: Vec<_> = self.keys.mods.extract_if(.., over).collect();
        for (code, _) in over {
            self.send_key(code, KeyState::Released, time);
        }
    }

    /// Nothing may stay pressed once it cannot be let go of.
    pub fn release_keys(&mut self) {
        let down = std::mem::take(&mut self.keys.down);
        let mods = std::mem::take(&mut self.keys.mods);
        let keys = down.into_iter().map(|(_, code)| code);
        let keys = keys.filter(|c| *c != HIDE && !MODS.contains(c));
        for code in keys.chain(mods.into_iter().map(|(code, _)| code)) {
            self.send_key(code, KeyState::Released, InputTime::now());
        }
    }

    fn send_key(&mut self, code: u32, state: KeyState, time: InputTime) {
        self.use_own_keys();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let (source, serial) = (self.keys.source, SERIAL_COUNTER.next_serial());
        keyboard.input_from_source::<(), _>(
            source,
            self,
            key(code),
            state,
            serial,
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    pub fn keys_moving(&self) -> bool {
        self.keys.was_on == self.output.name() && !self.keys.slide.settled()
    }

    pub fn step_keys(&mut self, dt: f64) {
        if self.keys_moving() {
            self.keys.slide.step(self.world.look.spring, dt);
        }
    }

    pub fn draw_keys(&self) -> Vec<Item> {
        let shown = self.keys.slide.value;
        let gone = shown <= 0.0 && self.keys.on.is_none();
        if gone || self.keys.was_on != self.output.name() || self.world.overview() {
            return Vec::new();
        }
        let look = &self.world.look;
        let theme = &look.theme;
        let size = self.screen_size();
        let tall = height(size.h, theme);
        let drop = tall * (1.0 - shown);
        let held = |code| self.keys.mods.iter().find(|m| m.0 == code).map(|m| m.1);
        let level = match (held(ALTGR), held(SHIFT)) {
            (Some(_), _) => 2,
            (_, Some(_)) => 1,
            _ => 0,
        };
        let (mut labels, mut plates) = (Vec::new(), Vec::new());
        for (code, r) in places(size.w, size.h, theme) {
            let r = Rect::new(r.x, r.y + drop, r.w, r.h);
            let n = u64::from(code);
            let lit = held(code).is_some() || self.keys.down.iter().any(|d| d.1 == code);
            let ink = if lit { look.on_accent() } else { look.text };
            let label = |key, text: &str, at, size, colour| {
                Item::Label(Label {
                    key: (key, n),
                    text: text.into(),
                    at,
                    align: Align::Centre,
                    size,
                    spacing: 0.0,
                    width: r.w,
                    scale: 1.0,
                    colour,
                    alpha: 1.0,
                })
            };
            let middle = r.centre();
            let at = (middle.x, middle.y).into();
            if let Some(name) = name(code) {
                let name = if held(code) == Some(Mod::Kept) {
                    "SHIFT"
                } else {
                    name
                };
                if !name.is_empty() {
                    labels.push(label("key", name, at, theme.keyboard_text * 0.8, ink));
                }
            } else if let Some(face) = self.keys.faces.iter().find(|f| f.code == code) {
                labels.push(label(
                    "key",
                    &face.levels[level],
                    at,
                    theme.keyboard_text,
                    ink,
                ));
                if let Some(hint) = face.hint().filter(|_| level == 0) {
                    let at = (r.x + r.w - 14.0, r.y + 14.0).into();
                    let ink = if lit { ink } else { theme.mute };
                    labels.push(label("key hint", hint, at, theme.keyboard_text * 0.6, ink));
                }
            }
            plates.push(Item::Panel(Panel {
                key: ("key", n),
                rect: Rectangle::new((r.x, r.y).into(), (r.w, r.h).into()),
                radius: theme.keyboard_radius,
                colour: if lit {
                    look.active_border
                } else {
                    theme.raise2
                },
                alpha: 1.0,
                border: None,
                join: None,
            }));
        }
        labels.append(&mut plates);
        labels.push(Item::Panel(Panel {
            key: ("keyboard", 0),
            rect: Rectangle::new((0.0, size.h - tall + drop).into(), (size.w, tall).into()),
            radius: 0.0,
            colour: look.panel,
            alpha: 1.0,
            border: None,
            join: None,
        }));
        labels
    }
}

/// The number the layout knows a key by.
fn key(code: u32) -> Keycode {
    Keycode::new(code + 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_fill_the_width() {
        for row in ROWS {
            assert_eq!(row.iter().map(|k| k.1).sum::<f64>(), WIDE);
        }
    }

    #[test]
    fn keys_stay_on_the_screen_and_apart() {
        for (w, h) in [(1920.0, 1200.0), (1200.0, 1920.0), (640.0, 360.0)] {
            let all = places(w, h, &Theme::default());
            for (i, (code, r)) in all.iter().enumerate() {
                assert!(r.x >= 0.0 && r.x + r.w <= w + 0.001, "{code}");
                assert!(r.y >= h / 2.0 && r.y + r.h <= h + 0.001, "{code}");
                let apart = |o: &Rect| {
                    r.x + r.w <= o.x + 0.001
                        || o.x + o.w <= r.x + 0.001
                        || r.y + r.h <= o.y + 0.001
                        || o.y + o.h <= r.y + 0.001
                };
                assert!(all[i + 1..].iter().all(|(_, o)| apart(o)), "{code}");
            }
        }
    }

    #[test]
    fn only_surprising_symbols_are_hinted() {
        let face = |a: &str, b: &str| Face {
            code: 0,
            levels: [a.into(), b.into(), String::new()],
        };
        assert_eq!(face("a", "A").hint(), None);
        assert_eq!(face("1", "!").hint(), Some("!"));
    }
}
