//! Saves how a workspace is arranged, and brings it back. Whoever asked keeps
//! the result: Knead does not store scenes itself.

use std::time::{Duration, Instant};

use knead_core::WindowId;
use knead_ipc::{Scene, SceneWindow};
use smithay::reexports::wayland_server::Resource;

use crate::state::Knead;

/// Windows that take longer than this to open are no longer waited for.
const PATIENCE: Duration = Duration::from_secs(30);

pub struct Restoring {
    scene: Scene,
    workspace: u64,
    slots: Vec<Option<WindowId>>,
    begun: Instant,
}

impl Knead {
    pub fn save_scene(&self) -> Result<Scene, String> {
        let (windows, layout) = self
            .world
            .save()
            .ok_or("there are no windows on this workspace")?;
        let windows = windows
            .into_iter()
            .map(|id| {
                let (app, title) = self.names(id);
                let (command, folder) = self.origin_of(id).unwrap_or_default();
                SceneWindow {
                    app: app.unwrap_or_default(),
                    title: title.unwrap_or_default(),
                    command,
                    folder,
                }
            })
            .collect();
        Ok(Scene {
            name: String::new(),
            windows,
            layout,
        })
    }

    /// The command a window's program was started with, and where.
    fn origin_of(&self, id: WindowId) -> Option<(Vec<String>, String)> {
        let pid = match self.windows.get(&id)?.x11_surface() {
            Some(x11) => i32::try_from(x11.pid()?).ok()?,
            None => {
                let client = self.toplevel(id)?.wl_surface().client()?;
                client.get_credentials(&self.display).ok()?.pid
            }
        };
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let words = line.split(|b| *b == 0).filter(|w| !w.is_empty());
        let command = words.map(|w| String::from_utf8_lossy(w).into_owned());
        let folder = std::fs::read_link(format!("/proc/{pid}/cwd"))
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        Some((command.collect(), folder))
    }

    /// Open everything in a scene on an empty workspace.
    pub fn restore_scene(&mut self, scene: Scene) -> Result<(), String> {
        if scene.windows.is_empty() || scene.windows.len() > 32 {
            return Err("a scene needs between 1 and 32 windows".into());
        }
        let workspace = self.world.empty_workspace();
        for window in scene.windows.iter().filter(|w| !w.command.is_empty()) {
            let mut command: Vec<String> = [
                "sh",
                "-c",
                "cd \"$1\" 2>/dev/null; shift; exec \"$@\"",
                "sh",
            ]
            .map(Into::into)
            .to_vec();
            command.push(window.folder.clone());
            command.extend(window.command.iter().cloned());
            self.spawn(&command);
        }
        self.restoring = Some(Restoring {
            slots: vec![None; scene.windows.len()],
            scene,
            workspace,
            begun: Instant::now(),
        });
        self.changed();
        self.refocus();
        Ok(())
    }

    /// A window opened. If a scene is waiting for it, put it in its place.
    pub fn place_in_scene(&mut self, id: WindowId) {
        let Some(mut r) = self.restoring.take() else {
            return;
        };
        if r.begun.elapsed() > PATIENCE {
            return;
        }
        let app = self.names(id).0.unwrap_or_default();
        let free = |i: &usize| r.slots[*i].is_none() && r.scene.windows[*i].app == app;
        if let Some(slot) = (0..r.slots.len()).find(free) {
            r.slots[slot] = Some(id);
            self.world.fill(r.workspace, &r.scene.layout, &r.slots);
        }
        if r.slots.iter().any(Option::is_none) {
            self.restoring = Some(r);
        }
    }
}
