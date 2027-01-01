//! Loads the user's settings and Lua, applies them, and watches for changes.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::Duration,
};

use knead_core::{
    config::{self, Bind, Inputs, Look, Mods, Trigger},
    rules::Rules,
    world::WorkspaceState,
};
use knead_lua::{Effect, Runtime};
use rustix::fs::inotify;
use serde_json::{Map, Value, json};
use smithay::reexports::calloop::{
    Interest, Mode, PostAction, RegistrationToken, generic::Generic, timer::TimeoutAction,
};
use tracing::{info, warn};

use crate::state::Knead;

/// Saving often touches a file more than once.
const SETTLE: Duration = Duration::from_millis(100);
/// Handlers can set each other off. Stop somewhere.
const MAX_ROUNDS: usize = 32;
/// Written by the wallpaper picker, beside the user's Lua.
const LOOK_FILE: &str = "look.json";
const RULES_FILE: &str = "rules.json";
const PREFERENCES: &str = "bos-settings-v2.json";
const JSON_FILES: [&str; 5] = [
    "binds.json",
    "settings.json",
    "monitors.json",
    "autostart.json",
    PREFERENCES,
];

#[derive(Default)]
pub struct Scripts {
    runtime: Option<Runtime>,
    timers: HashMap<u64, RegistrationToken>,
    settling: Option<RegistrationToken>,
    /// Why the newest config is not in use, if it is not.
    pub error: Option<String>,
    /// The layout changed since scripts were last told.
    pub dirty: bool,
    /// A theme file was written, whether it is in use or not.
    themes_changed: bool,
    seen: Seen,
}

/// What scripts were last told about.
#[derive(Default, Clone, PartialEq)]
struct Seen {
    focused: Option<u64>,
    workspace: usize,
    windows: BTreeMap<u64, usize>,
}

/// The picture BOS has up, for when Knead has not been given one.
fn breadpaper() -> Option<String> {
    let file = config_home()?.join("breadpaper/current.json");
    let all: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let first = all["outputs"].as_object()?.values().next()?;
    first.as_str().map(ToOwned::to_owned)
}

/// Everything read from disk, before any of it is used.
struct Loaded {
    binds: Vec<Bind>,
    look: Look,
    inputs: Inputs,
    rules: Rules,
    runtime: Option<Runtime>,
    problems: Vec<String>,
}

fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))
}

fn dir(variable: &str, name: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .or_else(|| Some(config_home()?.join(name)))
}

/// Where BOS Settings writes its JSON.
pub fn json_dir() -> Option<PathBuf> {
    dir("KNEAD_CONFIG_DIR", "hypr")
}

/// Where Knead keeps its own files: its Lua, its look, its themes.
fn knead_dir() -> Option<PathBuf> {
    dir("KNEAD_LUA_DIR", "knead")
}

/// Which of the two homes a config file comes from, if either is known:
/// Knead's own copy when there is one, and the hypr folder otherwise.
fn pick(knead: Option<&Path>, hypr: Option<&Path>, name: &str) -> Option<PathBuf> {
    let own = knead.map(|d| d.join(name));
    if own.as_ref().is_some_and(|p| p.exists()) {
        return own;
    }
    hypr.map(|d| d.join(name))
}

/// The file called `name` as Knead reads it.
pub fn config_file(name: &str) -> Option<PathBuf> {
    pick(knead_dir().as_deref(), json_dir().as_deref(), name)
}

/// First boot: bring the JSON files over from the hypr folder, so Knead
/// keeps its own copies from then on. With `KNEAD_CONFIG_DIR` set the hypr
/// folder is one made for a test, and nothing is brought over.
fn bring_over() {
    if std::env::var_os("KNEAD_CONFIG_DIR").is_some() {
        return;
    }
    let (Some(hypr), Some(knead)) = (json_dir(), knead_dir()) else {
        return;
    };
    copy_missing(&knead, &hypr);
}

/// Copy each file in `hypr` that `knead` does not have yet. Returns the
/// names copied.
fn copy_missing(knead: &Path, hypr: &Path) -> Vec<&'static str> {
    let mut done = Vec::new();
    if std::fs::create_dir_all(knead).is_err() {
        return done;
    }
    for name in JSON_FILES {
        let (from, to) = (hypr.join(name), knead.join(name));
        if !from.exists() || to.exists() {
            continue;
        }
        match std::fs::copy(&from, &to) {
            Ok(_) => {
                info!("copied {name} from {} to {}", from.display(), to.display());
                done.push(name);
            }
            Err(error) => warn!(
                "could not copy {} to {}: {error}",
                from.display(),
                to.display()
            ),
        }
    }
    done
}

/// Only there once something in it was changed.
fn preferences() -> Option<String> {
    std::fs::read_to_string(config_file(PREFERENCES)?).ok()
}

/// Put the theme and what was chosen in the panel on top of `settings.json`.
/// `theme` and `day` are for another theme or side of it than was chosen.
fn dress(look: &mut Look, theme: Option<&str>, day: Option<bool>) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(dir) = knead_dir() else {
        return problems;
    };
    let mut chosen = Map::new();
    if let Ok(text) = std::fs::read_to_string(dir.join(LOOK_FILE)) {
        match serde_json::from_str(&text) {
            Ok(all) => chosen = all,
            Err(error) => problems.push(format!("{LOOK_FILE}: {error}")),
        }
    }
    if let Some(name) = theme {
        chosen.insert("theme".into(), name.into());
    }
    let named = chosen.get("theme").and_then(Value::as_str);
    let name = named.unwrap_or(&look.theme_name).to_owned();
    let tone = chosen.get("tone").and_then(Value::as_str);
    let saved = match tone.map(str::to_lowercase).as_deref() {
        Some("light") => true,
        Some("dark") => false,
        // With the sun: the panel keeps note of where that is.
        _ => chosen.get("day") == Some(&Value::Bool(true)),
    };
    look.day_side = day.unwrap_or(saved);
    let mut values = Map::new();
    let mut other_side = Vec::new();
    if !name.is_empty() {
        match knead_core::theme::load_theme(&dir, &name, look.day_side) {
            Ok(good) => values = good,
            Err(error) => problems.push(format!("theme {name}: {error}")),
        }
        // Better told now than when the sun goes down.
        if let Ok(other) = knead_core::theme::load_theme(&dir, &name, !look.day_side) {
            let wrong = config::dress(&mut look.clone(), &other, &Map::new());
            let side = if look.day_side { "dark" } else { "light" };
            other_side.extend(wrong.into_iter().map(|why| (side, why)));
        }
    }
    let wrong = config::dress(look, &values, &chosen);
    problems.extend(wrong.iter().map(|why| format!("theme {name}: {why}")));
    for (side, why) in other_side.iter().filter(|(_, why)| !wrong.contains(why)) {
        problems.push(format!("theme {name}, {side}: {why}"));
    }
    if let Some(text) = preferences() {
        config::add_needs(look, &text);
    }
    if look.wallpaper.is_empty() {
        look.wallpaper = breadpaper().unwrap_or_default();
    }
    problems
}

/// Without `state`, the user's Lua is left alone.
fn load(state: Option<Value>) -> Loaded {
    let mut problems = Vec::new();
    let read = |name: &str| {
        let path = config_file(name)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(error) => {
                warn!("{}: {error}", path.display());
                None
            }
        }
    };
    let mut binds = Vec::new();
    if let Some(text) = read("binds.json") {
        match config::parse_binds(&text) {
            Ok((good, skipped)) => {
                binds = good;
                for why in skipped {
                    warn!("binds.json, {why}");
                }
            }
            Err(error) => problems.push(format!("binds.json: {error}")),
        }
    }
    let mut look = Look::default();
    let mut inputs = Inputs::default();
    if let Some(text) = read("settings.json") {
        inputs = config::parse_inputs(&text);
        match config::parse_look(&text) {
            Ok((good, skipped)) => {
                look = good;
                for why in skipped {
                    warn!("settings.json, {why}");
                }
            }
            Err(error) => problems.push(format!("settings.json: {error}")),
        }
    }
    if let Some(text) = preferences() {
        config::add_inputs(&mut inputs, &text);
    }
    // Chosen in the panel, so it wins over the file above but not over Lua.
    problems.extend(dress(&mut look, None, None));
    let mut rules = Rules::usual();
    let text = knead_dir().and_then(|d| std::fs::read_to_string(d.join(RULES_FILE)).ok());
    if let Some(text) = text {
        match Rules::parse(&text) {
            Ok(more) => rules.extend(more),
            Err(why) => problems.push(format!("{RULES_FILE}: {why}")),
        }
    }
    let runtime = knead_dir()
        .zip(state)
        .map_or(Ok(None), |(dir, state)| Runtime::load(&dir, state))
        .unwrap_or_else(|error| {
            problems.push(error);
            None
        });
    Loaded {
        binds,
        look,
        inputs,
        rules,
        runtime,
        problems,
    }
}

impl Knead {
    /// The first load uses whatever works, since there is nothing to go back to.
    pub fn start_config(&mut self) {
        if self.login || self.hidden.is_some() {
            // Only how things look, and how the keyboard and mouse work.
            let mut loaded = load(None);
            if self.hidden.is_some() {
                loaded.look.wallpaper.clear();
            }
            self.use_config(loaded);
            self.binds.clear();
            return;
        }
        bring_over();
        let loaded = load(Some(self.script_state()));
        self.scripts.error = join(&loaded.problems);
        self.use_config(loaded);
        self.report_config();
        self.watch_config();
        self.fire("bread.system.startup", &json!({}));
        self.run_effects();
    }

    /// Later loads are all or nothing.
    pub fn reload(&mut self) -> Result<(), String> {
        if self.hidden.is_some() {
            return Err("this desktop keeps the look it was made with".into());
        }
        let loaded = load(Some(self.script_state()));
        self.scripts.error = join(&loaded.problems);
        if loaded.problems.is_empty() {
            self.use_config(loaded);
            self.monitor_overrides.clear();
            self.use_monitors();
            self.broadcast("reloaded", &Value::Null);
        }
        self.report_config();
        self.scripts.error.clone().map_or(Ok(()), Err)
    }

    fn report_config(&mut self) {
        match self.scripts.error.clone() {
            None => info!(binds = self.binds.len(), "config loaded"),
            Some(error) => {
                warn!("config not used: {error}");
                self.notify("Knead could not use your config", &error, None, None);
            }
        }
    }

    fn use_config(&mut self, loaded: Loaded) {
        self.stop_repeat();
        for (_, token) in self.scripts.timers.drain() {
            self.handle.remove(token);
        }
        self.binds = loaded.binds;
        for extra in config::knead_binds() {
            let taken = |b: &Bind| b.mods == extra.mods && b.trigger.same(&extra.trigger);
            if !self.binds.iter().any(taken) {
                self.binds.push(extra);
            }
        }
        for i in 0..self.binds.len() {
            self.binds[i].mods = self.usual(self.binds[i].mods);
        }
        self.use_inputs(loaded.inputs);
        self.rules = loaded.rules;
        self.scripts.runtime = loaded.runtime;
        self.use_look(loaded.look);
        self.run_effects();
        self.redress_all();
        self.settle_places();
    }

    /// In a window, Alt takes the place of Super, which the desktop outside
    /// keeps for itself.
    pub fn usual(&self, mods: Mods) -> Mods {
        if self.tty.is_some() {
            mods
        } else {
            mods.super_to_alt()
        }
    }

    /// Add a keybind in place of any other for the same keys.
    pub fn bind(&mut self, mut bind: Bind) {
        self.unbind(bind.mods, &bind.trigger);
        bind.mods = self.usual(bind.mods);
        self.binds.push(bind);
    }

    pub fn unbind(&mut self, mods: Mods, trigger: &Trigger) {
        let mods = self.usual(mods);
        self.binds
            .retain(|b| b.mods != mods || !b.trigger.same(trigger));
    }

    /// Change settings by name, or none of them if one is wrong.
    pub fn set_look(&mut self, values: &Map<String, Value>) -> Result<(), String> {
        let mut look = self.world.look.clone();
        // A theme is a fresh start, or parts of the one before would stay.
        if values.contains_key("theme") || values.contains_key("tone") {
            let theme = values.get("theme").map(|name| {
                let name = name.as_str();
                name.ok_or("theme must be the name of a theme")
            });
            look = self.look_with(theme.transpose()?, values.get("tone"))?;
        }
        // Told along with the settings, but worked out from them.
        let given = values.iter().filter(|(key, _)| *key != "dressed");
        for (key, value) in given {
            if !look.set(key, value)? {
                return Err(format!("there is no setting called \"{key}\""));
            }
        }
        self.use_look(look);
        Ok(())
    }

    /// What another theme, or another side of it, would look like.
    pub fn look_with(&self, theme: Option<&str>, tone: Option<&Value>) -> Result<Look, String> {
        let mut now = self.world.look.clone();
        let name = theme.unwrap_or(&self.world.look.theme_name);
        // Only to find out which side is meant, or what is wrong with it.
        let day = match tone {
            Some(tone) => {
                now.set("tone", tone)?;
                Some(now.day_side)
            }
            None => None,
        };
        let text = config_file("settings.json").and_then(|p| std::fs::read_to_string(p).ok());
        let mut look = text
            .and_then(|t| config::parse_look(&t).ok())
            .unwrap_or_default()
            .0;
        match join(&dress(&mut look, Some(name), day)) {
            Some(why) => Err(why),
            None => Ok(look),
        }
    }

    /// Every theme file, and why it cannot be used if that is so.
    pub fn describe_themes(&self) -> Value {
        let files = knead_dir().and_then(|d| std::fs::read_dir(d.join("themes")).ok());
        let files = files.into_iter().flatten().flatten().map(|f| f.path());
        let files = files.filter(|p| p.extension().is_some_and(|e| e == "json"));
        let mut names: Vec<String> = files
            .filter_map(|p| Some(p.file_stem()?.to_str()?.to_owned()))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        let all = names.into_iter().map(|name| {
            let wrong = self.look_with(Some(&name), None).err();
            json!({ "name": name, "wrong": wrong })
        });
        json!({ "themes": all.collect::<Vec<_>>(), "chosen": self.world.look.theme_name })
    }

    fn use_look(&mut self, look: Look) {
        if self.world.look != look {
            let bar = self.world.look.bar_autohide != look.bar_autohide;
            self.on_each(|state| {
                state.world.set_look(look.clone());
                if bar {
                    state.layers_changed();
                }
                state.use_wallpaper();
                state.changed();
            });
            self.apply_effects();
            self.check_turning();
            let all = self.world.look.told();
            self.broadcast("settings", &all);
        }
    }

    /// Reload when a file is saved. The kernel says when, so this costs
    /// nothing while nothing changes.
    fn watch_config(&mut self) {
        if let Some(dir) = knead_dir()
            && let Err(error) = std::fs::create_dir_all(dir.join("themes"))
        {
            warn!("{}: {error}", dir.display());
        }
        let watch = || -> rustix::io::Result<_> {
            let flags = inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK;
            let events = inotify::init(flags)?;
            let add = |dir: Option<PathBuf>| {
                let mask = inotify::WatchFlags::CLOSE_WRITE
                    | inotify::WatchFlags::MOVED_TO
                    | inotify::WatchFlags::MOVED_FROM
                    | inotify::WatchFlags::DELETE;
                inotify::add_watch(&events, dir?, mask).ok()
            };
            let themes = knead_dir().map(|d| d.join("themes"));
            let watched = (add(json_dir()), add(knead_dir()), add(themes));
            Ok((events, watched))
        };
        let (events, (json, lua, themes)) = match watch() {
            Ok(all) => all,
            Err(error) => {
                warn!("changes to the config will not be noticed: {error}");
                return;
            }
        };
        let source = Generic::new(events, Interest::READ, Mode::Level);
        let added = self.handle.insert_source(source, move |_, events, state| {
            state.watch.woke(crate::slow::Why::Scripts);
            let mut space = [std::mem::MaybeUninit::uninit(); 4096];
            let mut reader = inotify::Reader::new(&**events, &mut space);
            let (mut ours, mut a_theme) = (false, false);
            while let Ok(event) = reader.next() {
                let name = event.file_name().and_then(|n| n.to_str().ok());
                let is_json = |name| Path::new(name).extension().is_some_and(|e| e == "json");
                a_theme |= themes == Some(event.wd()) && name.is_some_and(is_json);
                ours |= name.is_some_and(|name| {
                    (json == Some(event.wd()) && JSON_FILES.contains(&name))
                        || (lua == Some(event.wd())
                            && (JSON_FILES.contains(&name)
                                || [LOOK_FILE, RULES_FILE].contains(&name)
                                || Path::new(name).extension().is_some_and(|e| e == "lua")))
                });
            }
            if a_theme {
                state.scripts.themes_changed = true;
            }
            if ours || a_theme {
                state.reload_soon();
            }
            Ok(PostAction::Continue)
        });
        if let Err(error) = added {
            warn!("changes to the config will not be noticed: {error}");
        }
    }

    fn reload_soon(&mut self) {
        if let Some(token) = self.scripts.settling.take() {
            self.handle.remove(token);
        }
        self.scripts.settling = self.timer(SETTLE, |state| {
            state.scripts.settling = None;
            // Already reported, and there is nobody here to tell.
            let _ = state.reload();
            if std::mem::take(&mut state.scripts.themes_changed) {
                let all = state.describe_themes();
                state.broadcast("themes", &all);
            }
            TimeoutAction::Drop
        });
    }

    // Running scripts

    /// The function behind a key or a timer.
    pub fn call_script(&mut self, id: u64) {
        let state = self.script_state();
        if let Some(runtime) = &self.scripts.runtime
            && let Err(error) = runtime.call(id, state)
        {
            warn!("script: {error}");
        }
        self.run_effects();
    }

    pub fn fire(&mut self, event: &str, data: &Value) {
        self.broadcast(event, data);
        if let Some(runtime) = &self.scripts.runtime
            && runtime.listens(event)
        {
            for error in runtime.fire(event, data, self.script_state()) {
                warn!("script: {error}");
            }
        }
    }

    pub fn run_effects(&mut self) {
        for _ in 0..MAX_ROUNDS {
            let effects = match &self.scripts.runtime {
                Some(runtime) => runtime.take(),
                None => return,
            };
            if effects.is_empty() {
                return;
            }
            for effect in effects {
                self.run_effect(effect);
            }
        }
        warn!("scripts keep setting each other off, so some events were dropped");
        if let Some(runtime) = &self.scripts.runtime {
            runtime.take();
        }
    }

    fn run_effect(&mut self, effect: Effect) {
        match effect {
            Effect::Set(values) => {
                if let Err(why) = self.set_look(&values) {
                    warn!("script: {why}");
                }
            }
            Effect::Bind(bind) => self.bind(bind),
            Effect::Rule(rule) => self.add_rule(rule),
            Effect::Unbind(mods, trigger) => self.unbind(mods, &trigger),
            Effect::Ask(request) => self.script_asks(request),
            Effect::Act(action) => {
                if let Err(why) = self.act(&action) {
                    warn!("script: {why}");
                }
            }
            Effect::Timer { id, delay, repeat } => {
                let token = self.timer(delay, move |state| {
                    if !repeat {
                        state.scripts.timers.remove(&id);
                    }
                    state.call_script(id);
                    // It may have been cancelled, or replaced by a reload.
                    if repeat && state.scripts.timers.contains_key(&id) {
                        TimeoutAction::ToDuration(delay)
                    } else {
                        TimeoutAction::Drop
                    }
                });
                if let Some(token) = token {
                    self.scripts.timers.insert(id, token);
                }
            }
            Effect::Cancel(id) => {
                if let Some(token) = self.scripts.timers.remove(&id) {
                    self.handle.remove(token);
                }
            }
            Effect::Emit { event, data } => self.fire(&event, &data),
            Effect::Notify {
                message,
                title,
                urgency,
                timeout,
            } => self.notify(&title, &message, urgency.as_deref(), timeout),
        }
    }

    pub fn notify(&self, title: &str, message: &str, urgency: Option<&str>, timeout: Option<u64>) {
        let mut command = vec!["notify-send".to_owned()];
        command.extend(urgency.map(|u| format!("--urgency={u}")));
        command.extend(timeout.map(|t| format!("--expire-time={t}")));
        command.extend(["--".into(), title.into(), message.into()]);
        self.spawn(&command);
    }

    // What scripts can see

    /// Tell scripts what changed since the last time.
    pub fn tell_scripts(&mut self) {
        if !std::mem::take(&mut self.scripts.dirty) {
            return;
        }
        self.keep_names();
        self.tell_subscribers();
        self.list_windows();
        let mut now = Seen::default();
        for (here, space) in self.every_space() {
            if space.active && here {
                now.workspace = space.number;
            }
            for window in space.windows {
                now.windows.insert(window.id.0, space.number);
                if window.focused && here {
                    now.focused = Some(window.id.0);
                }
            }
        }
        if now == self.scripts.seen {
            return;
        }
        let before = std::mem::replace(&mut self.scripts.seen, now.clone());
        if self.scripts.runtime.is_none() && self.subscribers.is_empty() {
            return;
        }
        for (id, workspace) in &now.windows {
            let what = match before.windows.get(id) {
                None => "opened",
                Some(old) if old != workspace => "moved",
                Some(_) => continue,
            };
            let mut data = self.name_of(*id);
            data["id"] = json!(id);
            data["workspace"] = json!(workspace);
            self.fire(&format!("bread.knead.window.{what}"), &data);
        }
        for id in before.windows.keys() {
            if !now.windows.contains_key(id) {
                self.fire("bread.knead.window.closed", &json!({ "id": id }));
            }
        }
        if before.workspace != now.workspace {
            let data = json!({ "workspace": now.workspace, "previous": before.workspace });
            self.fire("bread.knead.workspace.changed", &data);
        }
        if before.focused != now.focused {
            let mut data = now.focused.map_or(json!({}), |id| self.name_of(id));
            data["id"] = json!(now.focused);
            self.fire("bread.knead.window.focused", &data);
        }
        self.run_effects();
    }

    /// Every workspace, and whether it is on the current screen.
    pub fn every_space(&self) -> Vec<(bool, WorkspaceState)> {
        let here = self.world.state().into_iter().map(|s| (true, s));
        let others = self.others.iter().flat_map(|m| m.world.state());
        here.chain(others.map(|s| (false, s))).collect()
    }

    fn name_of(&self, id: u64) -> Value {
        let (class, title) = self.names(knead_core::WindowId(id));
        json!({ "class": class, "title": title })
    }

    fn script_state(&self) -> Value {
        let (mut windows, mut active_window, mut active_workspace) = (Vec::new(), Value::Null, 1);
        let mut workspaces = Vec::new();
        for (here, space) in self.every_space() {
            if space.active && here {
                active_workspace = space.number;
            }
            workspaces.push(json!({ "id": space.number, "windows": space.windows.len() }));
            for window in space.windows {
                let mut entry = self.name_of(window.id.0);
                entry["id"] = json!(window.id);
                entry["workspace"] = json!(space.number);
                entry["floating"] = json!(window.floating);
                entry["fullscreen"] = json!(window.fullscreen);
                entry["rect"] = json!(window.rect);
                if window.focused && here {
                    active_window = entry.clone();
                }
                windows.push(entry);
            }
        }
        json!({
            "active_window": active_window,
            "active_workspace": active_workspace,
            "windows": windows,
            "workspaces": workspaces,
        })
    }
}

fn join(problems: &[String]) -> Option<String> {
    (!problems.is_empty()).then(|| problems.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("knead-config-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (knead, hypr) = (root.join("knead"), root.join("hypr"));
        std::fs::create_dir_all(&knead).unwrap();
        std::fs::create_dir_all(&hypr).unwrap();
        (knead, hypr)
    }

    #[test]
    fn kneads_own_file_wins() {
        let (knead, hypr) = dirs("pick");
        std::fs::write(hypr.join("settings.json"), "hypr").unwrap();
        assert_eq!(
            pick(Some(&knead), Some(&hypr), "settings.json"),
            Some(hypr.join("settings.json"))
        );
        std::fs::write(knead.join("settings.json"), "knead").unwrap();
        assert_eq!(
            pick(Some(&knead), Some(&hypr), "settings.json"),
            Some(knead.join("settings.json"))
        );
        assert_eq!(
            pick(None, Some(&hypr), "settings.json"),
            Some(hypr.join("settings.json"))
        );
        assert_eq!(pick(Some(&knead), None, "binds.json"), None);
        let _ = std::fs::remove_dir_all(knead.parent().unwrap());
    }

    #[test]
    fn first_boot_copies_only_what_is_missing() {
        let (knead, hypr) = dirs("copy");
        for name in ["binds.json", "settings.json", "monitors.json"] {
            std::fs::write(hypr.join(name), format!("from hypr: {name}")).unwrap();
        }
        std::fs::write(knead.join("settings.json"), "already kneads").unwrap();
        assert_eq!(copy_missing(&knead, &hypr), ["binds.json", "monitors.json"]);
        assert_eq!(
            std::fs::read_to_string(knead.join("settings.json")).unwrap(),
            "already kneads"
        );
        assert_eq!(
            std::fs::read_to_string(knead.join("binds.json")).unwrap(),
            "from hypr: binds.json"
        );
        assert!(copy_missing(&knead, &hypr).is_empty());
        let _ = std::fs::remove_dir_all(knead.parent().unwrap());
    }
}
