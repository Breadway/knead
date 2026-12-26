//! Decides what each screen shows, from `monitors.json` and what is plugged
//! in. For now every screen shows the same picture.

use knead_core::mirror::{common_area, shared_size};
use knead_render::{Found, PixelSize, Plan, Wanted};
use serde_json::Value;
use tracing::{info, warn};

use crate::{scripts::json_dir, state::Knead};

/// What `monitors.json` says about one screen.
#[derive(Debug, Clone, Default, PartialEq)]
struct Entry {
    size: Option<PixelSize>,
    rate: Option<f64>,
    scale: Option<f64>,
    disabled: bool,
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
        disabled: entry["disabled"] == true || entry["mode"] == "disable",
    }
}

/// What to show on the screens that are plugged in. Nothing if there are none.
pub fn plan(all: &Value, found: &[Found], lid_closed: bool) -> Option<Plan> {
    let known = |f: &Found| (f.clone(), entry(all, &f.name));
    let everything: Vec<(Found, Entry)> = found.iter().map(known).collect();
    let on = |(f, e): &&(Found, Entry)| !e.disabled && !(lid_closed && f.built_in);
    let mut used: Vec<_> = everything.iter().filter(on).cloned().collect();
    if used.is_empty() {
        // Better a screen that was turned off than none at all.
        used = everything.into_iter().take(1).collect();
    }
    used.sort_by_key(|(f, _)| !f.built_in);
    let (main, settings) = used.first()?;
    let own_size = |f: &Found, e: &Entry| {
        let wish = e.size.filter(|s| f.sizes.contains(s));
        wish.unwrap_or(f.best)
    };
    let own: Vec<PixelSize> = used.iter().map(|(f, e)| own_size(f, e)).collect();
    // Some screens accept more than they can really show, and shrink it.
    let real = |((f, _), own): (&(Found, Entry), &PixelSize)| -> Vec<PixelSize> {
        let fits = |s: &&PixelSize| s.0 <= own.0 && s.1 <= own.1;
        f.sizes.iter().filter(fits).copied().collect()
    };
    let sizes: Vec<_> = used.iter().zip(&own).map(real).collect();
    let shared = match &used[..] {
        [(f, e)] => Some(own_size(f, e)),
        _ => shared_size(&sizes),
    };
    let picture = shared.or_else(|| common_area(&own))?;
    let screens = used.iter().zip(&own).map(|((f, e), own)| {
        let size = shared.unwrap_or(*own);
        Wanted {
            name: f.name.clone(),
            size,
            // A rate is only meant for the size it was given with.
            rate: e.rate.filter(|_| e.size == Some(size)),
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
    let path = json_dir()?.join("monitors.json");
    match std::fs::read(path) {
        Ok(text) => serde_json::from_slice(&text).ok(),
        Err(_) => Some(Value::Null),
    }
}

impl Knead {
    /// Screens, the lid or `monitors.json` may have changed.
    pub fn use_monitors(&mut self) {
        let lid_closed = self.lid_closed;
        let Some(all) = settings() else {
            return;
        };
        let Some(screen) = self.gfx.screen() else {
            return;
        };
        let found = match screen.found() {
            Ok(found) => found,
            Err(error) => return warn!("could not look for screens: {error:#}"),
        };
        let Some(plan) = plan(&all, &found, lid_closed) else {
            info!("no screen is plugged in");
            return screen.unplug_all();
        };
        match screen.use_plans(vec![plan]) {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => return warn!("could not change the screens: {error:#}"),
        }
        self.resized();
        self.changed();
        // The answer that was being waited for may have gone with a screen.
        self.redraw_queued = false;
        self.queue_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn laptop() -> Found {
        Found {
            name: "eDP-1".into(),
            built_in: true,
            best: (1920, 1200),
            sizes: vec![(1280, 720), (1600, 1200), (1920, 1080), (1920, 1200)],
        }
    }

    fn monitor(best: PixelSize) -> Found {
        Found {
            name: "HDMI-A-1".into(),
            built_in: false,
            best,
            sizes: vec![(1280, 720), best],
        }
    }

    fn sizes(plan: &Plan) -> Vec<(&str, PixelSize)> {
        let one = |w| {
            let w: &Wanted = w;
            (w.name.as_str(), w.size)
        };
        plan.screens.iter().map(one).collect()
    }

    #[test]
    fn modes_are_read() {
        assert_eq!(mode("1920x1200@59.95"), Some(((1920, 1200), Some(59.95))));
        assert_eq!(mode("1920x1080@60Hz"), Some(((1920, 1080), Some(60.0))));
        assert_eq!(mode("1280x720"), Some(((1280, 720), None)));
        assert_eq!(mode("preferred"), None);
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
