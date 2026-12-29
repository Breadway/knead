//! Decides what each screen shows, from `monitors.json` and what is plugged
//! in, and moves windows when screens come and go.

use knead_core::{
    Rect, World, desk,
    mirror::{common_area, shared_size},
};
use knead_render::{Found, PixelSize, Plan, Vary, Wanted};
use serde_json::{Value, json};
use smithay::{
    desktop::layer_map_for_output,
    utils::{Physical, Size, Transform},
};
use tracing::{info, warn};

use crate::{desk::Monitor, scripts::config_file, state::Knead};

/// What `monitors.json` says about one screen.
#[derive(Debug, Clone, Default, PartialEq)]
struct Entry {
    size: Option<PixelSize>,
    rate: Option<f64>,
    scale: Option<f64>,
    position: Option<(f64, f64)>,
    /// The screen it copies.
    mirror: Option<String>,
    disabled: bool,
    turn: Transform,
    vary: Vary,
    hdr: bool,
}

/// The numbers Hyprland uses, which are Wayland's.
fn turn(number: &Value) -> Transform {
    match number.as_u64() {
        Some(1) => Transform::_90,
        Some(2) => Transform::_180,
        Some(3) => Transform::_270,
        Some(4) => Transform::Flipped,
        Some(5) => Transform::Flipped90,
        Some(6) => Transform::Flipped180,
        Some(7) => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

/// The numbers Hyprland uses.
fn vary(setting: &Value) -> Vary {
    match setting.as_u64() {
        Some(1) => Vary::Always,
        Some(2 | 3) => Vary::Fullscreen,
        _ if *setting == true => Vary::Always,
        _ => Vary::Never,
    }
}

/// A size as it is seen on a turned screen, and back again.
fn turned((w, h): PixelSize, turn: Transform) -> PixelSize {
    let seen = turn.transform_size(Size::<i32, Physical>::from((w.into(), h.into())));
    if seen.w == i32::from(w) {
        (w, h)
    } else {
        (h, w)
    }
}

/// Reads `1920x1200@60`, or `1920x1200`.
fn mode(text: &str) -> Option<(PixelSize, Option<f64>)> {
    let (size, rate) = match text.split_once('@') {
        Some((size, rate)) => (size, Some(rate.trim_end_matches("Hz").parse().ok()?)),
        None => (text, None),
    };
    let (w, h) = size.split_once('x')?;
    Some(((w.parse().ok()?, h.parse().ok()?), rate))
}

fn entry(all: &Value, name: &str) -> Entry {
    let found = all["monitors"].as_array();
    let Some(entry) = found.and_then(|a| a.iter().find(|m| m["output"] == name)) else {
        return Entry::default();
    };
    let mode = entry["mode"].as_str().and_then(mode);
    let scale = match &entry["scale"] {
        Value::String(text) => text.parse().ok(),
        other => other.as_f64(),
    };
    Entry {
        size: mode.map(|m| m.0),
        rate: mode.and_then(|m| m.1),
        scale: scale.map(|s: f64| s.clamp(0.5, 4.0)),
        position: entry["position"].as_str().and_then(desk::position),
        mirror: entry["mirror"].as_str().map(str::to_owned),
        disabled: entry["disabled"] == true || entry["mode"] == "disable",
        turn: turn(&entry["transform"]),
        vary: vary(&entry["vrr"]),
        hdr: entry["hdr"] == true || entry["hdr"] == 1,
    }
}

/// A picture, and where on the desk it was asked to be.
pub type Placed = (Plan, Option<(f64, f64)>);

/// What to show on the screens that are plugged in: one picture for each, but
/// only one for screens that mirror each other. The first is the main one.
pub fn plans(all: &Value, found: &[Found], lid_closed: bool) -> Vec<Placed> {
    let known = |f: &Found| (f.clone(), entry(all, &f.name));
    let everything: Vec<(Found, Entry)> = found.iter().map(known).collect();
    let on = |(f, e): &&(Found, Entry)| !e.disabled && !(lid_closed && f.built_in);
    let mut used: Vec<_> = everything.iter().filter(on).cloned().collect();
    if used.is_empty() {
        // Better a screen that was turned off than none at all.
        used = everything.into_iter().take(1).collect();
    }
    used.sort_by_key(|(f, _)| !f.built_in);
    // A mirror of a screen that is not there is a screen of its own.
    let source = |(f, e): &(Found, Entry)| {
        let named = |name: &&String| {
            used.iter()
                .any(|(o, _)| o.name == **name && o.name != f.name)
        };
        e.mirror.as_ref().filter(named).cloned()
    };
    let mut plans = Vec::new();
    for main in used.iter().filter(|u| source(u).is_none()) {
        let same = |u: &&(Found, Entry)| source(u).as_ref() == Some(&main.0.name);
        let mut group = vec![main.clone()];
        group.extend(used.iter().filter(same).cloned());
        plans.extend(plan(&group).map(|p| (p, main.1.position)));
    }
    plans
}

/// One picture for a group of screens. The first is the one it belongs to.
fn plan(used: &[(Found, Entry)]) -> Option<Plan> {
    let (main, settings) = used.first()?;
    let own_size = |f: &Found, e: &Entry| {
        let wish = e.size.filter(|s| f.sizes.contains(s));
        turned(wish.unwrap_or(f.best), e.turn)
    };
    let own: Vec<PixelSize> = used.iter().map(|(f, e)| own_size(f, e)).collect();
    // Some screens accept more than they can really show, and shrink it.
    let real = |((f, e), own): (&(Found, Entry), &PixelSize)| -> Vec<PixelSize> {
        let fits = |s: &&PixelSize| s.0 <= own.0 && s.1 <= own.1;
        let sizes = f.sizes.iter().map(|s| turned(*s, e.turn));
        sizes.filter(|s| fits(&s)).collect()
    };
    let sizes: Vec<_> = used.iter().zip(&own).map(real).collect();
    let shared = match used {
        [(f, e)] => Some(own_size(f, e)),
        _ => shared_size(&sizes),
    };
    let picture = shared.or_else(|| common_area(&own))?;
    let hdr = used
        .iter()
        .all(|(f, e)| e.hdr && f.hdr.is_some() && e.turn == Transform::Normal);
    let screens = used.iter().zip(&own).map(|((f, e), own)| {
        let size = turned(shared.unwrap_or(*own), e.turn);
        Wanted {
            name: f.name.clone(),
            size,
            // A rate is only meant for the size it was given with.
            rate: e.rate.filter(|_| e.size == Some(size)),
            turn: e.turn,
            vary: e.vary,
            hdr,
        }
    });
    Some(Plan {
        main: main.name.clone(),
        picture,
        scale: settings.scale.unwrap_or(1.0),
        screens: screens.collect(),
    })
}

/// Nothing if the file cannot be read, as while it is being written.
pub fn settings() -> Option<Value> {
    let path = config_file("monitors.json")?;
    match std::fs::read(path) {
        Ok(text) => serde_json::from_slice(&text).ok(),
        Err(_) => Some(Value::Null),
    }
}

fn with_overrides(mut all: Value, overrides: &[Value]) -> Value {
    if overrides.is_empty() {
        return all;
    }
    let mut monitors = all["monitors"].as_array().cloned().unwrap_or_default();
    monitors.retain(|m| overrides.iter().all(|o| o["output"] != m["output"]));
    monitors.extend(overrides.iter().cloned());
    if !all.is_object() {
        all = json!({});
    }
    all["monitors"] = monitors.into();
    all
}

fn is_built_in(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|p| name.starts_with(p))
}

/// Turn a screen, and leave the rest of its settings.
fn turn_one(all: &mut Value, name: &str, way: u32) {
    if !all.is_object() {
        *all = json!({});
    }
    if !all["monitors"].is_array() {
        all["monitors"] = json!([]);
    }
    let Some(monitors) = all["monitors"].as_array_mut() else {
        return;
    };
    match monitors.iter_mut().find(|m| m["output"] == name) {
        Some(monitor) => monitor["transform"] = way.into(),
        None => monitors.push(json!({ "output": name, "transform": way })),
    }
}

/// The size of a picture as apps count it.
fn seen(plan: &Plan) -> (f64, f64) {
    let (w, h) = plan.picture;
    (f64::from(w) / plan.scale, f64::from(h) / plan.scale)
}

impl Knead {
    /// Like `hyprctl monitors all -j`, so that one program can use both.
    pub fn describe_monitors(&mut self) -> Value {
        let all = self.monitor_settings().unwrap_or_default();
        let mut places: Vec<_> = self
            .others
            .iter()
            .map(|m| (m.output.name(), m.place))
            .collect();
        places.push((self.output.name(), self.place));
        let Some(screen) = self.gfx.screen() else {
            // The window that this Knead runs in.
            let size = self.output.current_mode().map(|m| m.size);
            let size = size.unwrap_or_default();
            return json!([{
                "name": self.output.name(), "width": size.w, "height": size.h,
                "refreshRate": 60.0, "x": 0, "y": 0,
                "scale": self.output.current_scale().fractional_scale(),
                "transform": 0, "mirrorOf": "none", "disabled": false, "availableModes": [],
            }]);
        };
        let found = screen.found().unwrap_or_default();
        let mode = |(size, rate): &(PixelSize, f64)| format!("{}x{}@{rate:.2}Hz", size.0, size.1);
        let one = |f: &Found| {
            let entry = entry(&all, &f.name);
            let now = screen.now(&f.name);
            let (size, rate, main) = now.unwrap_or((f.best, 60.0, &f.name));
            let place = places.iter().find(|(name, _)| name == main);
            let (x, y) = place.map_or((0.0, 0.0), |(_, r)| (r.x, r.y));
            json!({
                "name": f.name, "width": size.0, "height": size.1, "refreshRate": rate,
                "x": x.round(), "y": y.round(),
                "scale": entry.scale.unwrap_or(1.0),
                "transform": entry.turn as u32,
                "vrr": screen.varies(&f.name),
                "hdr": f.hdr.is_some() && entry.hdr,
                "hdrAvailable": f.hdr.is_some(),
                "mirrorOf": if main == f.name { "none" } else { main },
                "disabled": now.is_none(),
                "availableModes": f.modes.iter().map(mode).collect::<Vec<_>>(),
            })
        };
        found.iter().map(one).collect()
    }

    /// The file, with anything asked for over the socket in its place.
    fn monitor_settings(&self) -> Option<Value> {
        let mut all = with_overrides(settings()?, &self.monitor_overrides);
        if let Some(way) = self.turning.way {
            let names = self.screens();
            let only = names.first().filter(|_| names.len() == 1);
            if let Some(name) = names.iter().find(|n| is_built_in(n)).or(only) {
                turn_one(&mut all, name, way);
            }
        }
        Some(all)
    }

    pub fn override_monitors(&mut self, monitors: Vec<Value>) -> Result<(), String> {
        if self.tty.is_none() {
            return Err("this Knead runs in a window".into());
        }
        if monitors.iter().any(|m| !m["output"].is_string()) {
            return Err("every monitor needs an output".into());
        }
        for monitor in monitors {
            self.monitor_overrides
                .retain(|m| m["output"] != monitor["output"]);
            self.monitor_overrides.push(monitor);
        }
        self.use_monitors();
        Ok(())
    }

    /// Screens, the lid or `monitors.json` may have changed.
    pub fn use_monitors(&mut self) {
        let lid_closed = self.lid_closed;
        let Some(all) = self.monitor_settings() else {
            return;
        };
        let Some(screen) = self.gfx.screen() else {
            return;
        };
        let found = match screen.found() {
            Ok(found) => found,
            Err(error) => return warn!("could not look for screens: {error:#}"),
        };
        let placed = plans(&all, &found, lid_closed);
        if placed.is_empty() {
            info!("no screen is plugged in");
            return screen.unplug_all();
        }
        let wishes: Vec<_> = placed.iter().map(|(p, at)| (seen(p), *at)).collect();
        let names: Vec<_> = placed.iter().map(|(p, _)| p.main.clone()).collect();
        let changed = match screen.use_plans(placed.into_iter().map(|(p, _)| p).collect()) {
            Ok(changed) => changed,
            Err(error) => return warn!("could not change the screens: {error:#}"),
        };
        let shown = screen.pictures();
        let mut places = desk::arrange(&wishes);
        // X11 has nothing left of or above zero.
        let least = |f: fn(&Rect) -> f64| places.iter().map(f).fold(f64::MAX, f64::min);
        let (left, top) = (least(|r| r.x), least(|r| r.y));
        for r in &mut places {
            (r.x, r.y) = (r.x - left, r.y - top);
        }
        let places: Vec<_> = names.into_iter().zip(places).collect();
        let place = |name: &str| places.iter().find(|(n, _)| n == name).map(|(_, r)| *r);
        let moved = |m: &str, now: Rect| place(m).is_some_and(|r| r != now);
        let stays = !moved(&self.output.name(), self.place)
            && !self.others.iter().any(|m| moved(&m.output.name(), m.place));
        if !changed && stays || shown.is_empty() {
            return;
        }
        self.match_screens(&shown);
        for (name, place) in &places {
            self.on(name, |state| {
                state.place = *place;
                state.resized();
                state.changed();
                // The answer that was being waited for may have gone.
                state.frames.queued = false;
                state.queue_redraw();
            });
        }
        self.pointer_at = self.travel(self.corner() + self.pointer_at);
        self.repoint();
    }

    /// Have one [`Monitor`] for each picture. Windows on a screen that has
    /// gone move to another, and go back when it returns.
    fn match_screens(&mut self, shown: &[String]) {
        for name in shown {
            if self.screens().contains(name) {
                continue;
            }
            let Some(output) = self.gfx.screen().map(|s| s.output(name)) else {
                return;
            };
            info!("{name} was plugged in");
            let global = output.create_global::<Self>(&self.display);
            let mut world =
                World::new(Rect::new(0.0, 0.0, 1920.0, 1080.0), self.world.look.clone());
            world.set_places(&self.places);
            let mut back = vec![self.world.pack_for(name)];
            back.extend(self.others.iter_mut().map(|m| m.world.pack_for(name)));
            for luggage in back {
                world.move_in(luggage);
            }
            self.others.push(Monitor::new(output, global, world));
        }
        if !shown.contains(&self.output.name()) {
            self.go_to(&shown[0]);
        }
        let gone = |m: &mut Monitor| !shown.contains(&m.output.name());
        for mut monitor in self.others.extract_if(.., gone).collect::<Vec<_>>() {
            let name = monitor.output.name();
            info!("{name} was unplugged");
            let luggage = monitor.world.pack_all();
            self.world.unpack(luggage, Some(&name));
            for layer in layer_map_for_output(&monitor.output).layers() {
                layer.layer_surface().send_close();
            }
            self.display.remove_global::<Self>(monitor.global);
        }
        self.scripts.dirty = true;
        self.refocus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laptop() -> Found {
        Found {
            name: "eDP-1".into(),
            built_in: true,
            best: (1920, 1200),
            sizes: vec![(1280, 720), (1600, 1200), (1920, 1080), (1920, 1200)],
            modes: Vec::new(),
            hdr: None,
        }
    }

    fn monitor(best: PixelSize) -> Found {
        Found {
            name: "HDMI-A-1".into(),
            built_in: false,
            best,
            sizes: vec![(1280, 720), best],
            modes: Vec::new(),
            hdr: None,
        }
    }

    /// The only picture, where everything mirrors the laptop.
    fn plan(all: &Value, found: &[Found], lid: bool) -> Option<Plan> {
        let mut all = all.clone();
        if all.is_null() {
            all = json!({ "monitors": [{ "output": "HDMI-A-1", "mirror": "eDP-1" }] });
        }
        let mut made = plans(&all, found, lid);
        assert!(made.len() < 2);
        made.pop().map(|(p, _)| p)
    }

    #[test]
    fn screens_that_do_not_mirror_get_a_picture_each() {
        let all = json!({ "monitors": [
            { "output": "HDMI-A-1", "mode": "3840x2160@60", "scale": 2, "position": "-1920x0" },
        ]});
        let made = plans(&all, &[monitor((3840, 2160)), laptop()], false);
        assert_eq!(made.len(), 2);
        let (main, beside) = (&made[0], &made[1]);
        assert_eq!((main.0.main.as_str(), main.1), ("eDP-1", None));
        assert_eq!(main.0.picture, (1920, 1200), "nothing is shared");
        assert_eq!(beside.0.picture, (3840, 2160));
        assert_eq!((beside.0.scale, beside.1), (2.0, Some((-1920.0, 0.0))));
        assert_eq!(seen(&beside.0), (1920.0, 1080.0));
    }

    fn sizes(plan: &Plan) -> Vec<(&str, PixelSize)> {
        let one = |w| {
            let w: &Wanted = w;
            (w.name.as_str(), w.size)
        };
        plan.screens.iter().map(one).collect()
    }

    #[test]
    fn settings_from_the_socket_take_the_place_of_the_file() {
        let file = json!({ "monitors": [
            { "output": "eDP-1", "scale": "1.25" },
            { "output": "DVI-I-1", "transform": 1 },
        ]});
        let asked = [json!({ "output": "DVI-I-1", "mirror": "eDP-1" })];
        let made = with_overrides(file.clone(), &asked);
        assert_eq!(entry(&made, "eDP-1").scale, Some(1.25));
        assert_eq!(entry(&made, "DVI-I-1").mirror.as_deref(), Some("eDP-1"));
        assert_eq!(entry(&made, "DVI-I-1").turn, Transform::Normal);
        assert_eq!(with_overrides(file.clone(), &[]), file);
        let alone = with_overrides(Value::Null, &asked);
        assert_eq!(alone["monitors"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn turning_a_screen_keeps_its_other_settings() {
        let mut all = json!({ "monitors": [{ "output": "eDP-1", "scale": 1.5 }] });
        turn_one(&mut all, "eDP-1", 3);
        let one = entry(&all, "eDP-1");
        assert_eq!((one.scale, one.turn), (Some(1.5), Transform::_270));
        let mut none = Value::Null;
        turn_one(&mut none, "eDP-1", 1);
        assert_eq!(entry(&none, "eDP-1").turn, Transform::_90);
    }

    #[test]
    fn modes_are_read() {
        assert_eq!(mode("1920x1200@59.95"), Some(((1920, 1200), Some(59.95))));
        assert_eq!(mode("1920x1080@60Hz"), Some(((1920, 1080), Some(60.0))));
        assert_eq!(mode("1280x720"), Some(((1280, 720), None)));
        assert_eq!(mode("preferred"), None);
    }

    #[test]
    fn a_turned_screen_is_tall() {
        let all = json!({ "monitors": [
            { "output": "HDMI-A-1", "mode": "1920x1080@60", "transform": 1, "position": "-1080x-840" },
        ]});
        let made = plans(&all, &[monitor((1920, 1080)), laptop()], false);
        let tall = &made[1].0;
        assert_eq!((tall.picture, seen(tall)), ((1080, 1920), (1080.0, 1920.0)));
        let screen = &tall.screens[0];
        assert_eq!((screen.size, screen.rate), ((1920, 1080), Some(60.0)));
        assert_eq!(screen.turn, Transform::_90);
    }

    #[test]
    fn mirrored_screens_drop_to_the_size_they_share() {
        let all = json!({ "monitors": [
            { "output": "eDP-1", "mode": "1920x1200@60", "scale": "1.25" },
            { "output": "HDMI-A-1", "mode": "1920x1080@75", "mirror": "eDP-1" },
        ]});
        let both = [monitor((1920, 1080)), laptop()];
        let made = plan(&all, &both, false).unwrap();
        assert_eq!((made.main.as_str(), made.scale), ("eDP-1", 1.25));
        assert_eq!(made.picture, (1920, 1080));
        assert_eq!(
            sizes(&made),
            [("eDP-1", (1920, 1080)), ("HDMI-A-1", (1920, 1080))]
        );
        // The laptop's rate was for another size.
        assert_eq!(made.screens[0].rate, None);
        assert_eq!(made.screens[1].rate, Some(75.0));

        let alone = plan(&all, &both[1..], false).unwrap();
        assert_eq!(sizes(&alone), [("eDP-1", (1920, 1200))]);
        assert_eq!(alone.screens[0].rate, Some(60.0));
    }

    #[test]
    fn sizes_larger_than_the_screen_are_not_used() {
        let (mut one, mut two) = (laptop(), monitor((1920, 1080)));
        one.sizes.push((3840, 2160));
        two.sizes.push((3840, 2160));
        let made = plan(&Value::Null, &[one, two], false).unwrap();
        assert_eq!(made.picture, (1920, 1080));
    }

    #[test]
    fn without_a_shared_size_each_screen_keeps_its_own() {
        let mut wide = monitor((2560, 1080));
        wide.sizes = vec![(2560, 1080)];
        let made = plan(&Value::Null, &[laptop(), wide], false).unwrap();
        assert_eq!(made.picture, (1920, 1080));
        assert_eq!(
            sizes(&made),
            [("eDP-1", (1920, 1200)), ("HDMI-A-1", (2560, 1080))]
        );
    }

    #[test]
    fn closing_the_lid_leaves_only_the_other_screen() {
        let both = [laptop(), monitor((3840, 2160))];
        let made = plan(&Value::Null, &both, true).unwrap();
        assert_eq!(sizes(&made), [("HDMI-A-1", (3840, 2160))]);
        let made = plan(&Value::Null, &both[..1], true).unwrap();
        assert_eq!(sizes(&made), [("eDP-1", (1920, 1200))], "never none");
        assert_eq!(plan(&Value::Null, &[], false), None);
    }
}
