//! Saves how a workspace is arranged, and brings it back. Whoever asked keeps
//! the result: Knead does not store scenes itself.

use std::time::{Duration, Instant};

use knead_core::{WindowId, layout::Layout};
use knead_ipc::{Scene, SceneWindow};
use smithay::reexports::wayland_server::Resource;

use crate::state::Knead;

/// Windows that take longer than this to open are no longer waited for.
const PATIENCE: Duration = Duration::from_secs(30);

pub struct Restoring {
    scene: Scene,
    screen: String,
    workspace: u64,
    slots: Vec<Option<WindowId>>,
    begun: Instant,
    /// Leave the user on the workspace they are looking at.
    quiet: bool,
}

impl Knead {
    pub fn save_scene(&self) -> Result<Scene, String> {
        let (windows, layout) = self
            .world
            .save()
            .ok_or("there are no windows on this workspace")?;
        Ok(self.scene_of(windows, layout))
    }

    pub fn scene_of(&self, windows: Vec<WindowId>, layout: Layout) -> Scene {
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
        Scene {
            name: String::new(),
            windows,
            layout,
        }
    }

    pub fn process_of(&self, id: WindowId) -> Option<i32> {
        match self.windows.get(&id)?.x11_surface() {
            Some(x11) => i32::try_from(x11.pid()?).ok(),
            None => {
                let client = self.toplevel(id)?.wl_surface().client()?;
                Some(client.get_credentials(&self.display).ok()?.pid)
            }
        }
    }

    /// The command a window's program was started with, and where.
    fn origin_of(&self, id: WindowId) -> Option<(Vec<String>, String)> {
        let pid = self.process_of(id)?;
        // Its own command only means something inside its sandbox.
        let sandbox = std::fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info"));
        let name = sandbox.ok().and_then(|info| {
            let name = info.lines().find_map(|l| l.strip_prefix("name="))?;
            Some(name.to_owned())
        });
        if let Some(name) = name {
            return Some((vec!["flatpak".into(), "run".into(), name], String::new()));
        }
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
        self.open_apps(&scene, workspace);
        self.restoring.push(Restoring {
            slots: vec![None; scene.windows.len()],
            scene,
            screen: self.output.name(),
            workspace,
            begun: Instant::now(),
            quiet: false,
        });
        self.changed();
        self.refocus();
        Ok(())
    }

    fn open_apps(&mut self, scene: &Scene, workspace: u64) {
        for (slot, window) in scene.windows.iter().enumerate() {
            if window.command.is_empty() {
                continue;
            }
            let mut command: Vec<String> = [
                "sh",
                "-c",
                "cd \"$1\" 2>/dev/null; export KNEAD_SLOT=\"$2\"; shift 2; exec \"$@\"",
                "sh",
            ]
            .map(Into::into)
            .to_vec();
            command.push(window.folder.clone());
            command.push(ticket(&self.output.name(), workspace, slot));
            command.extend(window.command.iter().cloned());
            self.spawn(&command);
        }
    }

    /// Open the apps of several workspaces again, and show one of them.
    pub fn reopen(&mut self, scenes: Vec<Scene>, shown: Option<usize>) {
        let workspaces = self.world.expect(scenes.len());
        for (scene, workspace) in scenes.iter().zip(&workspaces) {
            if !scene.name.is_empty() {
                self.world.give_name(*workspace, Some(scene.name.clone()));
            }
        }
        if let Some(workspace) = shown.and_then(|n| workspaces.get(n)) {
            self.world.show_at_once(*workspace);
        }
        // An app with several windows opens them itself, or only the first.
        let mut opened: Vec<Vec<String>> = Vec::new();
        for (mut scene, workspace) in scenes.into_iter().zip(workspaces) {
            for window in &mut scene.windows {
                if opened.contains(&window.command) && !is_terminal(&window.app) {
                    window.command.clear();
                }
                opened.push(window.command.clone());
            }
            self.open_apps(&scene, workspace);
            self.restoring.push(Restoring {
                slots: vec![None; scene.windows.len()],
                scene,
                screen: self.output.name(),
                workspace,
                begun: Instant::now(),
                quiet: true,
            });
        }
        self.changed();
    }

    /// A window opened. If a scene is waiting for it, put it in its place.
    pub fn place_in_scene(&mut self, id: WindowId) -> bool {
        self.restoring.retain(|r| r.begun.elapsed() <= PATIENCE);
        let app = self.names(id).0.unwrap_or_default();
        let mut all = std::mem::take(&mut self.restoring);
        // Windows of the same app look alike, but we started each of them.
        let held = self.process_of(id).and_then(ticket_of);
        let find = |sure: bool| {
            all.iter().enumerate().find_map(|(n, r)| {
                let ours = |i: usize| held == Some(ticket(&r.screen, r.workspace, i));
                let free = |i: &usize| {
                    r.slots[*i].is_none() && r.scene.windows[*i].app == app && (!sure || ours(*i))
                };
                Some((n, (0..r.slots.len()).find(free)?))
            })
        };
        let place = find(true).or_else(|| find(false));
        let placed = place.is_some();
        if let Some((n, slot)) = place {
            let r = &mut all[n];
            r.slots[slot] = Some(id);
            let elsewhere = self.output.name() != r.screen;
            let luggage = elsewhere.then(|| self.world.send_away(id)).flatten();
            self.on(&r.screen, |state| {
                let shown = state.world.shown();
                if let Some(luggage) = luggage {
                    state.world.receive(luggage);
                }
                state.world.fill(r.workspace, &r.scene.layout, &r.slots);
                if r.quiet {
                    state.world.show_at_once(shown);
                }
                state.changed();
            });
        }
        all.retain(|r| r.slots.iter().any(Option::is_none));
        self.restoring = all;
        placed
    }
}

/// Tells a window that was opened again which place it had.
fn ticket(screen: &str, workspace: u64, slot: usize) -> String {
    format!("{}:{screen}:{workspace}:{slot}", std::process::id())
}

fn ticket_of(process: i32) -> Option<String> {
    let all = std::fs::read(format!("/proc/{process}/environ")).ok()?;
    let mut all = all.split(|b| *b == 0);
    let ticket = all.find_map(|v| v.strip_prefix(b"KNEAD_SLOT="))?;
    Some(String::from_utf8_lossy(ticket).into_owned())
}

/// Every terminal window is worth opening, even if they look the same.
fn is_terminal(app: &str) -> bool {
    ["kitty", "foot", "Alacritty", "org.wezfurlong.wezterm"].contains(&app)
}
