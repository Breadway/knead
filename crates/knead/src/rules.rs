//! Applies the user's rules to windows as they open, and to how they look.

use knead_core::{
    Action, WindowId, WorkspaceRef,
    rules::{About, Rule, Ruling},
};
use smithay::desktop::Window;

use crate::state::Knead;

/// How a window is drawn, if not like any other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drawn {
    pub opacity: f32,
    pub blur: bool,
    pub border: Option<f64>,
    pub rounding: Option<f64>,
    pub shadow: bool,
}

impl Default for Drawn {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blur: true,
            border: None,
            rounding: None,
            shadow: true,
        }
    }
}

impl Knead {
    fn about(&self, window: &Window) -> About {
        let (app, title) = Self::names_of(window);
        let x11 = window.x11_surface();
        let parent = window.toplevel().is_some_and(|t| t.parent().is_some());
        About {
            app: app.unwrap_or_default(),
            title: title.unwrap_or_default(),
            dialog: parent || x11.is_some_and(crate::x11::is_dialog),
            x11: x11.is_some(),
        }
    }

    pub fn ruling(&self, window: &Window) -> Ruling {
        self.rules.about(&self.about(window))
    }

    pub fn border_of(&self, id: WindowId) -> f64 {
        let own = self.drawn.get(&id).and_then(|d| d.border);
        own.unwrap_or(self.world.look.border)
    }

    /// Send a window that just opened where it belongs.
    pub fn send_by_rule(&mut self, id: WindowId) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let about = self.about(window);
        // A dialog stays with the window that asked for it.
        let ruling = self.rules.about(&about);
        let stays = about.dialog || self.world.is_pinned(id);
        let to = ruling.workspace.filter(|_| !stays);
        let Some(workspace) = to else {
            return;
        };
        let workspace = self
            .place_numbered(&workspace)
            .map_or(workspace, WorkspaceRef::Named);
        if let WorkspaceRef::Named(name) = &workspace {
            self.have_named(name);
        }
        // Only the user's own window takes the user along.
        let sent = if self.world.focused() == Some(id) {
            self.act(&Action::Move { workspace })
        } else {
            self.world.send_unseen(id, &workspace)
        };
        if let Err(why) = sent {
            tracing::debug!("rule: {why}");
        }
    }

    /// Work out again how a window is drawn, since its title may count.
    pub fn redress(&mut self, id: WindowId) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let ruling = self.ruling(window);
        let usual = Drawn::default();
        let drawn = Drawn {
            opacity: ruling.opacity.map_or(usual.opacity, |o| o as f32),
            blur: ruling.blur.unwrap_or(usual.blur),
            border: ruling.border,
            rounding: ruling.rounding,
            shadow: ruling.shadow.unwrap_or(usual.shadow),
        };
        let before = if drawn == usual {
            self.drawn.remove(&id)
        } else {
            self.drawn.insert(id, drawn)
        };
        if before.unwrap_or_default() != drawn {
            // Its app has another size with another border.
            self.on_each(Self::changed);
        }
    }

    /// The rules are different now.
    pub fn redress_all(&mut self) {
        for id in self.windows.keys().copied().collect::<Vec<_>>() {
            self.redress(id);
        }
        self.on_each(Self::queue_redraw);
    }

    pub fn add_rule(&mut self, rule: Rule) {
        self.rules.add(rule);
        self.redress_all();
    }
}
