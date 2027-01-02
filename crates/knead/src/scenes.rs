//! Saves how a workspace is arranged, and brings it back. Whoever asked keeps
//! the result: Knead does not store scenes itself.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use knead_core::{WindowId, layout::Layout};
use knead_ipc::{Scene, SceneWindow};
use smithay::reexports::wayland_server::Resource;

use crate::state::Knead;

/// Windows that take longer than this to open are no longer waited for.
const PATIENCE: Duration = Duration::from_secs(30);

/// Bread apps that restore their open work when started with no arguments.
/// They are opened once, so their saved state wins over the arguments of their
/// first start.
const RESUMES: [&str; 7] = [
    "bos-settings",
    "breadbin",
    "breadcalc",
    "breadcode",
    "breadedit",
    "breadhelp",
    "breadweb",
];

pub struct Restoring {
    scene: Scene,
    screen: String,
    workspace: u64,
    slots: Vec<Option<WindowId>>,
    begun: Instant,
    /// Leave the user on the workspace they are looking at.
    quiet: bool,
    /// Wait for the shell and the login services to start first.
    waiting: bool,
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
        let screen = self.output.name();
        self.open_apps(&scene, workspace, &screen, false);
        self.restoring.push(Restoring {
            slots: vec![None; scene.windows.len()],
            scene,
            screen,
            workspace,
            begun: Instant::now(),
            quiet: false,
            waiting: false,
        });
        self.changed();
        self.refocus();
        Ok(())
    }

    fn open_apps(&self, scene: &Scene, workspace: u64, screen: &str, resume: bool) {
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
            command.push(ticket(screen, workspace, slot));
            command.extend(window.command.iter().cloned());
            let envs: &[(&str, &str)] = if resume {
                &[(crate::keeper::RESUME, "1")]
            } else {
                &[]
            };
            self.spawn_with(&command, envs);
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
        let screen = self.output.name();
        // An app with several windows opens them itself, or only the first.
        let mut opened: Vec<Vec<String>> = Vec::new();
        for (mut scene, workspace) in scenes.into_iter().zip(workspaces) {
            for window in &mut scene.windows {
                bring_back(window, &mut opened);
            }
            self.restoring.push(Restoring {
                slots: vec![None; scene.windows.len()],
                scene,
                screen: screen.clone(),
                workspace,
                begun: Instant::now(),
                quiet: true,
                waiting: true,
            });
        }
        self.changed();
    }

    /// The command lines of the apps that will open after a crash, as `/proc`
    /// shows them.
    pub fn opening_commands(&self) -> impl Iterator<Item = String> + '_ {
        self.restoring
            .iter()
            .filter(|restoring| restoring.waiting)
            .flat_map(|restoring| command_lines(&restoring.scene))
    }

    /// Open the apps that were open before a crash. They wait until the shell
    /// and the login services are starting, since they talk to them.
    pub fn open_reopened(&mut self) {
        let mut opening = Vec::new();
        for restoring in &mut self.restoring {
            if !std::mem::take(&mut restoring.waiting) {
                continue;
            }
            opening.push((
                restoring.screen.clone(),
                restoring.workspace,
                restoring.scene.clone(),
            ));
        }
        for (screen, workspace, scene) in opening {
            self.on(&screen, |state| {
                state.open_apps(&scene, workspace, &screen, true);
            });
        }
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

/// Whether an app brings back its own open work when started with no arguments.
fn resumes_itself(window: &SceneWindow) -> bool {
    let Some(program) = window.command.first() else {
        return false;
    };
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    // A breadbin file picker is a dialog for another app, not the files app.
    if name == "breadbin" && window.app == "breadbin-picker" {
        return false;
    }
    RESUMES.contains(&name)
}

/// The command lines of a scene's apps, as `/proc` shows them.
fn command_lines(scene: &Scene) -> impl Iterator<Item = String> + '_ {
    scene
        .windows
        .iter()
        .filter(|window| !window.command.is_empty())
        .map(|window| window.command.join(" "))
}

/// Change a window's command for coming back after a crash, and leave out
/// anything that already has an app coming back.
fn bring_back(window: &mut SceneWindow, opened: &mut Vec<Vec<String>>) {
    if window.command.is_empty() {
        return;
    }
    let command = if resumes_itself(window) {
        vec![window.command[0].clone()]
    } else {
        window.command.clone()
    };
    if !is_terminal(&window.app) && opened.contains(&command) {
        window.command.clear();
        return;
    }
    opened.push(command.clone());
    window.command = command;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, command: &[&str]) -> SceneWindow {
        SceneWindow {
            app: app.into(),
            title: String::new(),
            command: command.iter().map(|word| (*word).into()).collect(),
            folder: String::new(),
        }
    }

    #[test]
    fn bread_apps_that_keep_their_state_start_fresh() {
        for (app, program) in [
            ("bos-settings", "/usr/bin/bos-settings"),
            ("breadbin", "/usr/bin/breadbin"),
            ("breadcalc", "/usr/bin/breadcalc"),
            ("breadcode", "/usr/bin/breadcode"),
            ("breadedit", "/usr/bin/breadedit"),
            ("breadhelp", "/usr/bin/breadhelp"),
            ("breadweb", "/usr/bin/breadweb"),
        ] {
            let mut one = window(app, &[program, "some-argument"]);
            let mut opened = Vec::new();
            bring_back(&mut one, &mut opened);
            assert_eq!(one.command, [program]);
        }
    }

    #[test]
    fn other_apps_keep_their_command() {
        for command in [
            ["/usr/bin/breadman", "--view", "upcoming"].as_slice(),
            ["/usr/bin/breadview", "/home/me/picture.png"].as_slice(),
        ] {
            let mut one = window("other", command);
            let mut opened = Vec::new();
            bring_back(&mut one, &mut opened);
            assert_eq!(one.command, command);
        }
    }

    #[test]
    fn a_file_picker_is_not_the_files_app() {
        let command = ["breadbin", "--pick"];
        let mut one = window("breadbin-picker", &command);
        let mut opened = Vec::new();
        bring_back(&mut one, &mut opened);
        assert_eq!(one.command, command);
    }

    #[test]
    fn a_resumed_app_opens_only_once() {
        let mut all = [
            window("breadweb", &["breadweb", "https://one.test"]),
            window("breadweb", &["breadweb", "https://two.test"]),
        ];
        let mut opened = Vec::new();
        for one in &mut all {
            bring_back(one, &mut opened);
        }
        assert_eq!(all[0].command, ["breadweb"]);
        assert!(all[1].command.is_empty());
    }

    #[test]
    fn every_terminal_window_still_opens() {
        let mut all = [
            window("kitty", &["kitty", "--title", "one", "sleep", "600"]),
            window("kitty", &["kitty", "--title", "one", "sleep", "600"]),
        ];
        let mut opened = Vec::new();
        for one in &mut all {
            bring_back(one, &mut opened);
        }
        assert_eq!(all[0].command, all[1].command);
        assert_eq!(all[0].command.len(), 5);
    }

    #[test]
    fn an_app_without_a_command_is_left_as_it_is() {
        let mut one = window("breadweb", &[]);
        let mut opened = Vec::new();
        bring_back(&mut one, &mut opened);
        assert!(one.command.is_empty());
        assert!(opened.is_empty());
    }

    #[test]
    fn an_app_waiting_to_open_is_known_by_the_command_it_will_have() {
        let mut one = window("breadweb", &["breadweb", "https://one.test"]);
        let mut opened = Vec::new();
        bring_back(&mut one, &mut opened);
        let scene = Scene {
            name: String::new(),
            windows: vec![one, window("breadbin", &[])],
            layout: Layout::default(),
        };
        let lines: Vec<String> = command_lines(&scene).collect();
        assert_eq!(lines, ["breadweb"]);
    }
}
