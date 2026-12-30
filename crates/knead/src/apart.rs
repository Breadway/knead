//! Gives every app a systemd scope of its own once it has a window. Apps that
//! Knead starts would otherwise share the login's scope with Knead, and nobody
//! could tell how much memory each uses, or limit one and not the desktop.

use std::{collections::HashMap, fs, sync::mpsc};

use tracing::{debug, warn};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::Value,
};

use crate::state::Knead;

/// An app, and the first of its processes.
type App = (String, i32);

#[derive(Default)]
pub struct Apart {
    to: Option<mpsc::Sender<App>>,
}

fn scope_of(pid: i32) -> Option<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    Some(text.lines().find_map(|l| l.strip_prefix("0::"))?.to_owned())
}

/// The parent, from `/proc/PID/stat`. The name before it may hold anything.
fn parent_in(stat: &str) -> Option<i32> {
    stat.rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// `first` and everything it started, as far as those are in `all`.
fn family(first: i32, all: &HashMap<i32, i32>) -> Vec<i32> {
    let mut found = vec![first];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        let new = all
            .iter()
            .filter(|(pid, of)| **of == parent && !found.contains(pid));
        let new: Vec<_> = new.map(|(pid, _)| *pid).collect();
        found.extend(new);
        next += 1;
    }
    found
}

/// Only letters, digits, dots and underscores mean themselves in a unit's name.
fn unit(app: &str, pid: i32) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_';
    let app: String = app
        .chars()
        .take(80)
        .map(|c| if plain(c) { c } else { '_' })
        .collect();
    let app = if app.is_empty() { "app" } else { &app };
    format!("app-knead-{app}-{pid}.scope")
}

fn move_out(manager: &Proxy, ours: &str, (app, pid): &App) -> zbus::Result<()> {
    // An app that is elsewhere has been given a place already.
    if scope_of(*pid).as_deref() != Some(ours) {
        return Ok(());
    }
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    let parents = processes.filter_map(|p| {
        let pid = p.file_name().to_str()?.parse().ok()?;
        let parent = parent_in(&fs::read_to_string(p.path().join("stat")).ok()?)?;
        (scope_of(pid).as_deref() == Some(ours)).then_some((pid, parent))
    });
    let family = family(*pid, &parents.collect());
    let us = std::process::id() as i32;
    // Whatever Knead runs under stays, and so does Knead.
    if family.contains(&us) {
        return Ok(());
    }
    let pids: Vec<u32> = family.into_iter().map(|p| p as u32).collect();
    let about = [
        ("PIDs", Value::from(pids)),
        ("Slice", Value::from("app.slice")),
        ("Description", Value::from(app.as_str())),
        ("CollectMode", Value::from("inactive-or-failed")),
    ];
    let more: [(&str, Vec<(&str, Value)>); 0] = [];
    let name = unit(app, *pid);
    manager.call_method(
        "StartTransientUnit",
        &(name.as_str(), "fail", &about[..], &more[..]),
    )?;
    debug!("{name} started");
    Ok(())
}

fn work(from: &mpsc::Receiver<App>) -> zbus::Result<()> {
    let bus = Connection::session()?;
    let manager = Proxy::new(
        &bus,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )?;
    let Some(ours) = scope_of(std::process::id() as i32) else {
        return Ok(());
    };
    for app in from {
        if let Err(error) = move_out(&manager, &ours, &app) {
            debug!("{} stays with Knead: {error}", app.0);
        }
    }
    Ok(())
}

impl Knead {
    /// An app has a window. In a window ourselves, the desktop outside does
    /// this, so there only a test asks for it.
    pub fn set_apart(&mut self, app: String, pid: i32) {
        if self.login || self.tty.is_none() && std::env::var_os("KNEAD_APART").is_none() {
            return;
        }
        let to = self.apart.to.get_or_insert_with(|| {
            let (to, from) = mpsc::channel();
            std::thread::spawn(move || {
                if let Err(error) = work(&from) {
                    warn!("apps share a scope with Knead: {error}");
                }
            });
            to
        });
        let _ = to.send((app, pid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_programs_do_not_confuse() {
        assert_eq!(parent_in("7 (a) b) S 3 7 7 0"), Some(3));
        assert_eq!(parent_in("7 (cut"), None);
        assert_eq!(
            unit("org.gnome.Nautilus", 5),
            "app-knead-org.gnome.Nautilus-5.scope"
        );
        assert_eq!(unit("my app/../x-1", 5), "app-knead-my_app_.._x_1-5.scope");
        assert_eq!(unit("", 5), "app-knead-app-5.scope");
    }

    #[test]
    fn an_app_takes_what_it_started_along() {
        let all = HashMap::from([(2, 1), (3, 2), (4, 3), (5, 1), (6, 5)]);
        let mut found = family(2, &all);
        found.sort_unstable();
        assert_eq!(found, [2, 3, 4]);
    }
}
