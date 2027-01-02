//! Remembers which windows are open and whether the screen is locked, so that
//! both can be brought back after a crash. It is kept in memory-backed storage
//! that only the user can read, and is gone after a normal exit.

use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf, time::Duration};

use knead_ipc::Scene;
use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::timer::TimeoutAction;
use tracing::{info, warn};

use crate::{keeper, state::Knead};

/// Changes often come together, so they are saved together.
const SETTLE: Duration = Duration::from_secs(1);
/// Apps that have not opened by then are no longer waited for.
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    locked: bool,
    screens: Vec<Screen>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Screen {
    name: String,
    /// Which of the workspaces was being shown.
    shown: Option<usize>,
    workspaces: Vec<Scene>,
}

#[derive(Default)]
pub struct Memory {
    last: Session,
    pub dirty: bool,
    waiting: bool,
}

fn file() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let keeper = keeper::pid()?;
    Some(dir.join(format!("knead-session-{keeper}.json")))
}

fn load() -> Option<Session> {
    serde_json::from_slice(&fs::read(file()?).ok()?).ok()
}

pub fn forget() {
    if let Some(file) = file() {
        let _ = fs::remove_file(file);
    }
}

pub fn was_locked() -> bool {
    load().is_some_and(|s| s.locked)
}

fn store(session: &Session) -> std::io::Result<()> {
    let Some(path) = file() else {
        return Ok(());
    };
    let new = path.with_extension("new");
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    out.write_all(&serde_json::to_vec(session)?)?;
    fs::rename(new, path)
}

impl Knead {
    fn write_session(&self) {
        if let Err(error) = store(&self.memory.last) {
            warn!("the session is not being remembered: {error}");
        }
    }

    /// Saved at once, since nothing may be shown after a crash if it was
    /// locked.
    pub fn remember_lock(&mut self) {
        if keeper::pid().is_some() && self.hidden.is_none() {
            self.memory.last.locked = self.locked();
            self.write_session();
        }
    }

    pub fn remember_soon(&mut self) {
        let ours = keeper::pid().is_some() && self.hidden.is_none();
        if !std::mem::take(&mut self.memory.dirty) || self.memory.waiting || !ours {
            return;
        }
        self.memory.waiting = true;
        self.timer(SETTLE, |state| {
            state.memory.waiting = false;
            state.remember();
            TimeoutAction::Drop
        });
    }

    fn remember(&mut self) {
        // Until everything is back, what was saved before is worth more.
        if !self.restoring.is_empty() {
            return;
        }
        let mut screens = Vec::new();
        self.on_each(|state| {
            let mut screen = Screen {
                name: state.output.name(),
                ..Screen::default()
            };
            for (shown, windows, layout, name) in state.world.save_all() {
                if shown {
                    screen.shown = Some(screen.workspaces.len());
                }
                screen.workspaces.push(Scene {
                    name: name.unwrap_or_default(),
                    ..state.scene_of(windows, layout)
                });
            }
            screens.push(screen);
        });
        screens.sort_by(|a, b| a.name.cmp(&b.name));
        if self.memory.last.screens != screens {
            self.memory.last.screens = screens;
            self.write_session();
        }
    }

    /// Carry on where the last Knead crashed.
    pub fn recover(&mut self) {
        let Some(session) = load() else {
            // Not knowing whether it was locked is no reason to show anything.
            warn!("nothing was saved before the crash, so the screen is locked");
            self.lock_after_crash();
            return;
        };
        info!(locked = session.locked, "carrying on after a crash");
        self.memory.last = session.clone();
        if session.locked {
            self.lock_after_crash();
        }
        if !keeper::reopen() {
            self.notify(
                "Knead crashed more than once",
                "Your apps were not opened again, in case one of them is the cause.",
                None,
                None,
            );
            return;
        }
        let main = self.output.name();
        for screen in session.screens {
            let here = self.screens().contains(&screen.name);
            let name = if here { &screen.name } else { &main };
            self.on(name, |state| {
                let shown = screen.shown.filter(|_| here);
                state.reopen(screen.workspaces, shown);
            });
        }
        self.timer(PATIENCE, |state| {
            state.restoring.clear();
            state.on_each(|state| {
                state.world.stop_expecting();
                state.changed();
            });
            TimeoutAction::Drop
        });
        self.notify(
            "Knead crashed and started again",
            "Your apps are being opened again. Bread apps bring back what they had open; anything not saved in other apps is lost.",
            None,
            None,
        );
    }
}
