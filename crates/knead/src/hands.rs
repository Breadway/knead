//! Clicks, typing and pictures asked for over the socket. Only desktops made
//! for agents take these, so none can land on the user's by mistake.

use std::path::Path;

use knead_core::WindowId;
use knead_ipc::{Reply, Request};
use knead_render::{Item, Target};
use serde_json::{Value, json};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState},
    input::{
        keyboard::{FilterResult, Keycode, Keysym, xkb},
        pointer::AxisFrame,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::seat::WaylandFocus,
};

use crate::{input::LEFT, state::Knead};

const RIGHT: u32 = 273;
const MIDDLE: u32 = 274;
/// These are eight more than the kernel's.
const SHIFT: Keycode = Keycode::new(50);
/// Text with other letters than the keyboard has goes in pieces of this many.
const PIECE: usize = 200;
/// Stops on the way of a drag, so that apps notice it.
const STEPS: u32 = 12;

fn modifier(name: &str) -> Option<Keycode> {
    Some(Keycode::new(match name {
        "ctrl" | "control" => 37,
        "shift" => 50,
        "alt" => 64,
        "super" | "logo" => 133,
        "altgr" => 108,
        _ => return None,
    }))
}

/// The key somebody means by a name such as `enter` or `F5`.
fn named(name: &str) -> Option<Keysym> {
    let mut letters = name.chars();
    if let (Some(c), None) = (letters.next(), letters.next()) {
        return Some(typed(c));
    }
    let name = match name.to_lowercase().as_str() {
        "enter" => "Return",
        "esc" => "Escape",
        "del" => "Delete",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "backspace" => "BackSpace",
        _ => name,
    };
    let sym = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    (sym != Keysym::NoSymbol).then_some(sym)
}

fn typed(c: char) -> Keysym {
    match c {
        '\n' | '\r' => Keysym::Return,
        '\t' => Keysym::Tab,
        c => Keysym::from_char(c),
    }
}

impl Knead {
    pub fn use_hands(&mut self, request: Request) -> Reply {
        if self.hidden.is_none() {
            return Reply::failed("only a desktop made with open_desk takes this");
        }
        let done = match request {
            Request::Point { x, y } => self.point(x, y),
            Request::Click {
                x,
                y,
                button,
                times,
            } => self.click_at((x, y), button.as_deref(), times.unwrap_or(1)),
            Request::Drag { from, to } => self.drag(from, to),
            Request::Scroll { x, y, down, right } => self.scroll((x, y), down, right),
            Request::Type { text } => self.type_text(&text),
            Request::Press { keys } => self.press_keys(&keys),
            Request::Shot {
                file,
                window,
                pointer,
            } => {
                return match self.shot(&file, window.map(WindowId), pointer) {
                    Ok((w, h)) => Reply::done(Some(json!({ "w": w, "h": h }))),
                    Err(why) => Reply::failed(why),
                };
            }
            Request::Glance { most, file, turn } => {
                return match self.glance(most, &file, turn) {
                    Ok(seen) => Reply::done(Some(seen)),
                    Err(why) => Reply::failed(why),
                };
            }
            _ => Err("not something for hands".into()),
        };
        match done {
            Ok(()) => Reply::done(None),
            Err(why) => Reply::failed(why),
        }
    }

    /// Places are counted in the pixels of a picture of the whole desktop.
    fn place_of(&self, (x, y): (f64, f64)) -> Result<Point<f64, Logical>, String> {
        let size = self.output.current_mode().map(|m| m.size);
        let size = size.unwrap_or_default();
        let inside = (0.0..f64::from(size.w)).contains(&x) && (0.0..f64::from(size.h)).contains(&y);
        if !inside {
            return Err(format!("{x}, {y} is outside of {}x{}", size.w, size.h));
        }
        Ok((x / self.scale(), y / self.scale()).into())
    }

    pub fn point(&mut self, x: f64, y: f64) -> Result<(), String> {
        let at = self.place_of((x, y))?;
        self.pointer(at, InputTime::now());
        Ok(())
    }

    fn click_at(
        &mut self,
        (x, y): (f64, f64),
        button: Option<&str>,
        times: u32,
    ) -> Result<(), String> {
        let button = match button {
            None | Some("left") => LEFT,
            Some("right") => RIGHT,
            Some("middle") => MIDDLE,
            Some(other) => return Err(format!("there is no {other} button")),
        };
        if !(1..=3).contains(&times) {
            return Err("click one to three times".into());
        }
        self.point(x, y)?;
        for _ in 0..times {
            self.button(button, ButtonState::Pressed, InputTime::now());
            self.button(button, ButtonState::Released, InputTime::now());
        }
        Ok(())
    }

    fn drag(&mut self, from: (f64, f64), to: (f64, f64)) -> Result<(), String> {
        self.place_of(to)?;
        self.point(from.0, from.1)?;
        self.button(LEFT, ButtonState::Pressed, InputTime::now());
        for step in 1..=STEPS {
            let along = |a: f64, b: f64| a + (b - a) * f64::from(step) / f64::from(STEPS);
            self.point(along(from.0, to.0), along(from.1, to.1))?;
        }
        self.button(LEFT, ButtonState::Released, InputTime::now());
        Ok(())
    }

    /// `down` and `right` are in steps of a mouse wheel.
    fn scroll(&mut self, (x, y): (f64, f64), down: i32, right: i32) -> Result<(), String> {
        self.point(x, y)?;
        let pointer = self.seat.get_pointer().ok_or("there is no pointer")?;
        let mut frame = AxisFrame::new(InputTime::now()).source(AxisSource::Wheel);
        for (axis, steps) in [(Axis::Vertical, down), (Axis::Horizontal, right)] {
            let steps = steps.clamp(-100, 100);
            if steps != 0 {
                frame = frame
                    .value(axis, f64::from(steps) * 15.0)
                    .v120(axis, steps * 120);
            }
        }
        pointer.axis(self, frame);
        pointer.frame(self);
        Ok(())
    }

    fn somebody_listens(&self) -> Result<(), String> {
        let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
        if focus.is_some_and(|f| f.wl_surface().is_some()) {
            Ok(())
        } else {
            Err("no window has the keyboard".into())
        }
    }

    /// The key that gives this, and whether Shift is needed.
    fn key_for(&mut self, sym: Keysym) -> Option<(Keycode, bool)> {
        let keyboard = self.seat.get_keyboard()?;
        keyboard.with_xkb_state(self, |keys| {
            let xkb = keys.xkb().lock().ok()?;
            let layout = xkb.active_layout().0;
            // SAFETY: the keymap does not outlive the lock on it.
            let map = unsafe { xkb.keymap() };
            let codes = map.min_keycode().raw()..=map.max_keycode().raw();
            [0, 1].into_iter().find_map(|level| {
                let gives = |code: &Keycode| {
                    map.key_get_syms_by_level(*code, layout, level) == [sym].as_slice()
                };
                let code = codes.clone().map(Keycode::new).find(gives)?;
                Some((code, level == 1))
            })
        })
    }

    pub fn send_code(&mut self, code: Keycode, state: KeyState) {
        if let Some(keyboard) = self.seat.get_keyboard() {
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.input::<(), _>(self, code, state, serial, InputTime::now(), |_, _, _| {
                FilterResult::Forward
            });
        }
    }

    /// Press these keys in order, and let go of them the other way round.
    fn tap(&mut self, codes: &[Keycode]) {
        for code in codes {
            self.send_code(*code, KeyState::Pressed);
        }
        for code in codes.iter().rev() {
            self.send_code(*code, KeyState::Released);
        }
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        self.somebody_listens()?;
        let mut foreign = Vec::new();
        for c in text.chars() {
            let sym = typed(c);
            if let Some((code, shift)) = self.key_for(sym) {
                self.type_foreign(&mut foreign);
                if shift {
                    self.tap(&[SHIFT, code]);
                } else {
                    self.tap(&[code]);
                }
            } else {
                foreign.push(sym);
                if foreign.len() == PIECE {
                    self.type_foreign(&mut foreign);
                }
            }
        }
        self.type_foreign(&mut foreign);
        Ok(())
    }

    /// Letters that no key gives.
    fn type_foreign(&mut self, syms: &mut Vec<Keysym>) {
        if let Some(keyboard) = self.seat.get_keyboard()
            && !syms.is_empty()
        {
            keyboard.inject_text_keysyms(self, syms, InputTime::now());
            syms.clear();
        }
    }

    /// Keys as people write them, such as `ctrl+shift+t`.
    fn press_keys(&mut self, keys: &str) -> Result<(), String> {
        self.somebody_listens()?;
        // The last one may be a plus itself.
        let (before, last) = match keys.strip_suffix("++") {
            Some(before) => (Some(before), "+"),
            None => match keys.rsplit_once('+') {
                Some((before, last)) if !last.is_empty() => (Some(before), last),
                _ => (None, keys),
            },
        };
        let mut codes = Vec::new();
        for name in before.into_iter().flat_map(|b| b.split('+')) {
            let code = modifier(&name.trim().to_lowercase());
            codes.push(code.ok_or_else(|| format!("\"{name}\" cannot be held"))?);
        }
        let last = last.trim();
        if let Some(code) = modifier(&last.to_lowercase()) {
            codes.push(code);
        } else {
            let found = named(last).and_then(|sym| self.key_for(sym));
            let (code, shift) = found.ok_or_else(|| format!("there is no key \"{last}\""))?;
            if shift && !codes.contains(&SHIFT) {
                codes.push(SHIFT);
            }
            codes.push(code);
        }
        self.tap(&codes);
        Ok(())
    }

    fn glance(&mut self, most: u32, file: &Path, turn: Option<u64>) -> Result<Value, String> {
        let now = self.hidden.as_ref().map_or(0, |h| h.turn);
        if turn == Some(now) {
            return Ok(json!({ "turn": now }));
        }
        self.settle();
        let main = self.output.name();
        let whole = self.gfx.mode(&main).size;
        let most = f64::from(most.clamp(64, 4096));
        let part = (most / f64::from(whole.w.max(whole.h))).min(1.0);
        let side = |n: i32| ((f64::from(n) * part).round() as i32).max(1);
        let size = (side(whole.w), side(whole.h));
        let mut items: Vec<Item> = self.pointer_item().into_iter().collect();
        items.extend(self.scene());
        let mut pixels = Vec::new();
        let target = Target::Pixels(&mut pixels);
        let scale = self.scale() * part;
        self.gfx
            .copy_screen(&main, &items, scale, true, (0, 0), size, target)
            .map_err(|e| format!("{e:#}"))?;
        std::fs::write(file, pixels).map_err(|e| e.to_string())?;
        Ok(json!({ "turn": now, "w": size.0, "h": size.1 }))
    }

    /// Write a PNG of the desktop, or of one window.
    fn shot(
        &mut self,
        file: &Path,
        window: Option<WindowId>,
        pointer: bool,
    ) -> Result<(i32, i32), String> {
        if !file.is_absolute() {
            return Err("the file needs its whole path".into());
        }
        // Windows are where they are going to be, and not on the way.
        self.settle();
        let (main, scale) = (self.output.name(), self.scale());
        let mut pixels = Vec::new();
        let target = Target::Pixels(&mut pixels);
        let (made, size) = if let Some(id) = window {
            let window = self.windows.get(&id).cloned().ok_or("no such window")?;
            let surface = window.wl_surface().ok_or("it has nothing to show")?;
            let geometry = window.geometry();
            let long = |n: i32| ((f64::from(n) * scale).round() as i32).max(1);
            let size = (long(geometry.size.w), long(geometry.size.h));
            let gfx = &mut self.gfx;
            let made = gfx.copy_window(&main, &surface, geometry, None, scale, size, target);
            (made, size)
        } else {
            let mut items: Vec<Item> = self.pointer_item().into_iter().collect();
            items.extend(self.scene());
            let size = self.gfx.mode(&main).size;
            let size = (size.w, size.h);
            let gfx = &mut self.gfx;
            let made = gfx.copy_screen(&main, &items, scale, pointer, (0, 0), size, target);
            (made, size)
        };
        made.map_err(|e| format!("{e:#}"))?;
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        image::RgbaImage::from_raw(size.0 as u32, size.1 as u32, pixels)
            .ok_or("the picture has the wrong size")?
            .save_with_format(file, image::ImageFormat::Png)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_the_names_people_use() {
        assert_eq!(named("enter"), Some(Keysym::Return));
        assert_eq!(named("f5"), Some(Keysym::F5));
        assert_eq!(named("a"), Some(Keysym::a));
        assert_eq!(named("space"), Some(Keysym::space));
        assert_eq!(named("pagedown"), Some(Keysym::Page_Down));
        assert_eq!(named("nonsense"), None);
        assert_eq!(typed('\n'), Keysym::Return);
    }
}
