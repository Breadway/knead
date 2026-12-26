//! Keeps the names of workspaces, so that they are there after a restart.

use std::{collections::BTreeMap, path::PathBuf};

use knead_core::{Action, WorkspaceRef, action::check_name};
use tracing::warn;

use crate::state::Knead;

/// The names on each screen, in order.
pub type Names = BTreeMap<String, Vec<String>>;

fn file() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let state = state.filter(|p| p.is_absolute());
    let state =
        state.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")));
    Some(state?.join("knead/workspaces.json"))
}

fn load() -> Names {
    let text = file().and_then(|f| std::fs::read(f).ok());
    let all = text.and_then(|t| serde_json::from_slice(&t).ok());
    all.unwrap_or_default()
}

fn store(names: &Names) -> std::io::Result<()> {
    let Some(path) = file() else {
        return Ok(());
    };
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("new");
    std::fs::write(&new, serde_json::to_vec_pretty(names)?)?;
    std::fs::rename(new, path)
}

impl Knead {
    /// Make the workspaces that had a name last time.
    pub fn restore_names(&mut self) {
        let names = load();
        let screens = self.screens();
        self.places = self.rules.places();
        for (screen, names) in &names {
            // Kept here until that screen is plugged in.
            let away = !screens.contains(screen);
            let on = if away { &screens[0] } else { screen };
            for name in names {
                let known = self.places.contains(name) || self.screen_with(name).is_some();
                if check_name(name).is_err() || known {
                    continue;
                }
                let home = away.then(|| screen.clone());
                self.on(on, |state| state.world.add_named(name.clone(), home));
            }
        }
        self.names = Some(names);
        self.settle_places();
        if !crate::keeper::recovering() {
            if let Some(first) = self.places.first().cloned() {
                self.have_named(&first);
            }
            self.on_each(|state| state.world.show_first());
        }
        self.on_each(Self::changed);
    }

    /// Write the names down if they are not what they were.
    pub fn keep_names(&mut self) {
        if self.names.is_none() {
            return;
        }
        let mut now = Names::new();
        self.on_each(|state| {
            for (name, home) in state.world.names() {
                // The rules know these.
                if state.places.contains(&name) {
                    continue;
                }
                let screen = home.unwrap_or_else(|| state.output.name());
                now.entry(screen).or_default().push(name);
            }
        });
        if self.names.as_ref() != Some(&now) {
            if let Err(error) = store(&now) {
                warn!("the names of workspaces are not being kept: {error}");
            }
            self.names = Some(now);
        }
    }

    /// Number the workspaces that rules send windows to, in the order of the
    /// rules. They are made when they are needed.
    pub fn settle_places(&mut self) {
        // Not before the names from last time are back.
        if self.names.is_none() {
            return;
        }
        let places = self.rules.places();
        for old in std::mem::replace(&mut self.places, places.clone()) {
            if !places.contains(&old) {
                self.on_each(|state| state.world.drop_name(&old));
            }
        }
        self.on_each(|state| {
            state.world.set_places(&places);
            state.changed();
        });
        self.refocus();
    }

    /// Tell the screen in use which workspaces the others have.
    pub fn mind_the_others(&mut self) {
        let others = self.others.iter().flat_map(|m| m.world.names());
        let names = others.map(|(name, _)| name).collect();
        self.world.set_away(names);
    }

    /// Make a workspace with this name, if there is none.
    pub fn have_named(&mut self, name: &str) {
        if self.screen_with(name).is_none() {
            self.world.add_named(name.to_owned(), None);
        }
    }

    /// The name of a workspace that the rules have given this number.
    pub fn place_numbered(&self, workspace: &WorkspaceRef) -> Option<String> {
        match workspace {
            WorkspaceRef::Number(n) => self.places.get((*n as usize).checked_sub(1)?).cloned(),
            _ => None,
        }
    }

    fn screen_with(&self, name: &str) -> Option<String> {
        if self.world.has_name(name) {
            return Some(self.output.name());
        }
        let on = self.others.iter().find(|m| m.world.has_name(name))?;
        Some(on.output.name())
    }

    pub fn name_workspace(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        let shown = self.world.shown();
        if name.is_empty() {
            self.world.give_name(shown, None);
        } else {
            check_name(name)?;
            let mine = self.world.state();
            let same = |n: &Option<String>| n.as_deref() == Some(name);
            if mine.iter().any(|w| w.active && same(&w.name)) {
                return Ok(());
            }
            if self.screen_with(name).is_some() {
                return Err(format!("another workspace is called \"{name}\""));
            }
            self.world.give_name(shown, Some(name.to_owned()));
        }
        self.changed();
        Ok(())
    }

    /// Go to a named workspace on whichever screen has it, and take the
    /// focused window along if `with` is set.
    pub fn go_to_named(&mut self, name: &str, with: bool) -> Result<(), String> {
        if self.places.iter().any(|p| p == name) {
            self.have_named(name);
        }
        let screen = self.screen_with(name);
        let screen = screen.ok_or_else(|| format!("no workspace is called \"{name}\""))?;
        let workspace = WorkspaceRef::Named(name.to_owned());
        let go = Action::Focus {
            direction: None,
            workspace: Some(workspace.clone()),
        };
        if screen == self.output.name() {
            return self.lay_out(&if with { Action::Move { workspace } } else { go });
        }
        let luggage = if with {
            let id = self.world.focused().ok_or("no window is focused")?;
            self.world.send_away(id)
        } else {
            None
        };
        self.jump_to(&screen);
        self.lay_out(&go)?;
        if let Some(luggage) = luggage {
            self.world.receive(luggage);
            self.windows_moved();
        }
        Ok(())
    }
}
