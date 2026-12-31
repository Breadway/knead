//! Runs the user's Lua.
//!
//! Scripts never touch the compositor directly. They read a copy of its state
//! and leave [`Effect`]s, which Knead carries out once the script has
//! finished. A script that fails while loading therefore changes nothing.
//!
//! What scripts in breadd have as well comes from `bread_lua`.

mod limit;

use std::{cell::RefCell, collections::BTreeMap, path::Path, rc::Rc, time::Duration};

use bread_lua::{matches_pattern, to_lua};
use knead_core::{
    Action,
    config::{self, Bind, Look, Mods, Trigger},
};
use knead_ipc::Request;
use limit::Limit;
use mlua::{
    Error, Function, Lua, LuaOptions, LuaSerdeExt, RegistryKey, StdLib, Table, Value as LuaValue,
    Variadic,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

const LOAD_TIME: Duration = Duration::from_millis(500);
/// Nothing is drawn while a script runs, so this is short.
const CALL_TIME: Duration = Duration::from_millis(50);
const MEMORY: usize = 64 * 1024 * 1024;
const MAX_FILE: u64 = 1024 * 1024;
/// Something a script asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Already checked, so applying it cannot fail.
    Set(Map<String, Value>),
    Bind(Bind),
    Rule(knead_core::rules::Rule),
    Unbind(Mods, Trigger),
    Act(Action),
    /// About a desktop for agents and scripts.
    Ask(Request),
    Timer {
        id: u64,
        delay: Duration,
        repeat: bool,
    },
    Cancel(u64),
    Emit {
        event: String,
        data: Value,
    },
    Notify {
        message: String,
        title: String,
        urgency: Option<String>,
        timeout: Option<u64>,
    },
}

struct Callback {
    function: Rc<RegistryKey>,
    /// Set for event handlers.
    pattern: Option<String>,
    once: bool,
}

#[derive(Default)]
struct Shared {
    next_id: u64,
    callbacks: BTreeMap<u64, Callback>,
    effects: Vec<Effect>,
    state: Value,
}

impl Shared {
    fn add(&mut self, function: RegistryKey, pattern: Option<String>, once: bool) -> u64 {
        self.next_id += 1;
        let callback = Callback {
            function: Rc::new(function),
            pattern,
            once,
        };
        self.callbacks.insert(self.next_id, callback);
        self.next_id
    }
}

type Handle = Rc<RefCell<Shared>>;

pub struct Runtime {
    // Dropped before the state it was made in.
    shared: Handle,
    limit: Limit,
    lua: Lua,
}

impl Runtime {
    /// Runs `init.lua` from `dir`, or returns nothing if there is none.
    pub fn load(dir: &Path, state: Value) -> Result<Option<Self>, String> {
        let path = dir.join("init.lua");
        match std::fs::read(&path) {
            Ok(source) => Self::from_source(&source, dir, state).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn from_source(source: &[u8], dir: &Path, state: Value) -> Result<Self, String> {
        let shared = Handle::default();
        shared.borrow_mut().state = state;
        let (lua, limit) = prepare(dir, &shared).map_err(|e| explain(&e))?;
        let (result, _) = limit.run(&lua, LOAD_TIME, || {
            lua.load(source).set_name("@init.lua").exec()
        });
        result.map_err(|e| explain(&e))?;
        Ok(Self { shared, limit, lua })
    }

    pub fn listens(&self, event: &str) -> bool {
        self.shared.borrow().callbacks.values().any(|c| {
            c.pattern
                .as_deref()
                .is_some_and(|pattern| matches_pattern(pattern, event))
        })
    }

    /// Runs every handler for an event. One failing does not stop the rest.
    pub fn fire(&self, event: &str, data: &Value, state: Value) -> Vec<String> {
        let ids: Vec<u64> = self
            .shared
            .borrow()
            .callbacks
            .iter()
            .filter(|(_, c)| {
                c.pattern
                    .as_deref()
                    .is_some_and(|p| matches_pattern(p, event))
            })
            .map(|(id, _)| *id)
            .collect();
        self.shared.borrow_mut().state = state;
        let message = serde_json::json!({
            "event": event, "data": data, "source": "Knead",
            "timestamp": bread_lua::now_unix_ms(),
        });
        ids.into_iter()
            .filter_map(|id| self.run(id, &message).err())
            .collect()
    }

    /// Runs the function behind a timer or a key.
    pub fn call(&self, id: u64, state: Value) -> Result<(), String> {
        self.shared.borrow_mut().state = state;
        self.run(id, &Value::Null)
    }

    /// What scripts have asked for since the last call.
    pub fn take(&self) -> Vec<Effect> {
        std::mem::take(&mut self.shared.borrow_mut().effects)
    }

    fn run(&self, id: u64, argument: &Value) -> Result<(), String> {
        let function = {
            let mut shared = self.shared.borrow_mut();
            // An earlier handler for the same event may have removed it.
            let Some(callback) = shared.callbacks.get(&id) else {
                return Ok(());
            };
            let function = callback.function.clone();
            if callback.once {
                shared.callbacks.remove(&id);
            }
            function
        };
        let (result, overran) = self.limit.run(&self.lua, CALL_TIME, || {
            let function: Function = self.lua.registry_value(&function)?;
            function.call::<_, ()>(to_lua(&self.lua, argument)?)
        });
        self.lua.expire_registry_values();
        if overran {
            let mut shared = self.shared.borrow_mut();
            shared.callbacks.remove(&id);
            shared.effects.push(Effect::Cancel(id));
        }
        result.map_err(|e| {
            let off = if overran {
                ", so it was turned off"
            } else {
                ""
            };
            format!("{}{off}", explain(&e))
        })
    }
}

/// The first line of the real cause, without Lua's stack trace.
fn explain(error: &Error) -> String {
    let why = first_line(error);
    match bread_lua::only_in_breadd(&why) {
        Some(name) => {
            format!("{why}. bread.{name} is only in breadd, so this belongs in ~/.config/bread")
        }
        None => why,
    }
}

fn first_line(error: &Error) -> String {
    match error {
        Error::CallbackError { cause, .. } => first_line(cause),
        Error::MemoryError(_) => "used too much memory".into(),
        other => {
            let text = other.to_string();
            let line = text.lines().next().unwrap_or("failed");
            line.trim_start_matches("runtime error: ").to_owned()
        }
    }
}

fn fail(message: impl std::fmt::Display) -> Error {
    Error::RuntimeError(message.to_string())
}

fn prepare(dir: &Path, shared: &Handle) -> mlua::Result<(Lua, Limit)> {
    let libraries = StdLib::COROUTINE
        | StdLib::TABLE
        | StdLib::OS
        | StdLib::STRING
        | StdLib::UTF8
        | StdLib::MATH
        | StdLib::PACKAGE;
    let lua = Lua::new_with(libraries, LuaOptions::default())?;
    lua.set_memory_limit(MEMORY)?;
    {
        let package: Table = lua.globals().get("package")?;
        let dir = dir.display();
        package.set("path", format!("{dir}/?.lua;{dir}/?/init.lua"))?;
        let bread = lua.create_table()?;
        events(&lua, &bread, shared)?;
        tools(&lua, &bread, shared)?;
        bread_lua::install_helpers(&lua, &bread)?;
        bread_lua::install_logging(&lua, &bread, |level, text| match level {
            "log" => tracing::info!("script: {text}"),
            _ => tracing::warn!("script: {text}"),
        })?;
        bread.set("knead", knead(&lua, shared)?)?;
        lua.globals().set("bread", bread.clone())?;
        lua.load(include_str!("prelude.lua"))
            .set_name("@prelude.lua")
            .call::<_, ()>(bread)?;
    }
    let limit = Limit::new(&lua)?;
    Ok((lua, limit))
}

fn events(lua: &Lua, bread: &Table, shared: &Handle) -> mlua::Result<()> {
    for (name, once) in [("on", false), ("once", true)] {
        let handle = shared.clone();
        let subscribe = move |lua: &Lua, (pattern, function): (String, Function)| {
            let key = lua.create_registry_value(function)?;
            Ok(handle.borrow_mut().add(key, Some(pattern), once))
        };
        bread.set(name, lua.create_function(subscribe)?)?;
    }
    for (name, repeat) in [("after", false), ("every", true)] {
        let handle = shared.clone();
        let start = move |lua: &Lua, (delay, function): (f64, Function)| {
            let delay = bread_lua::delay(delay, repeat)?;
            let key = lua.create_registry_value(function)?;
            let mut shared = handle.borrow_mut();
            let id = shared.add(key, None, !repeat);
            shared.effects.push(Effect::Timer { id, delay, repeat });
            Ok(id)
        };
        bread.set(name, lua.create_function(start)?)?;
    }
    let handle = shared.clone();
    let off = move |_: &Lua, id: u64| Ok(handle.borrow_mut().callbacks.remove(&id).is_some());
    bread.set("off", lua.create_function(off)?)?;

    let handle = shared.clone();
    let cancel = move |_: &Lua, id: u64| {
        let mut shared = handle.borrow_mut();
        shared.effects.push(Effect::Cancel(id));
        Ok(shared.callbacks.remove(&id).is_some())
    };
    bread.set("cancel", lua.create_function(cancel)?)?;

    let handle = shared.clone();
    let emit = move |lua: &Lua, (event, data): (String, LuaValue)| {
        let data = bread_lua::event_data(lua, data);
        let mut shared = handle.borrow_mut();
        shared.effects.push(Effect::Emit { event, data });
        Ok(())
    };
    bread.set("emit", lua.create_function(emit)?)
}

#[derive(Deserialize, Default)]
struct NotifyOptions {
    title: Option<String>,
    urgency: Option<String>,
    timeout: Option<u64>,
}

fn tools(lua: &Lua, bread: &Table, shared: &Handle) -> mlua::Result<()> {
    let handle = shared.clone();
    let exec = move |_: &Lua, command: String| {
        let action = Action::Exec { command };
        handle.borrow_mut().effects.push(Effect::Act(action));
        Ok(())
    };
    bread.set("exec", lua.create_function(exec)?)?;

    let handle = shared.clone();
    let notify = move |lua: &Lua, (message, options): (String, Option<LuaValue>)| {
        let options: NotifyOptions = match options {
            Some(options) => lua.from_value(options)?,
            None => NotifyOptions::default(),
        };
        handle.borrow_mut().effects.push(Effect::Notify {
            message,
            title: options.title.unwrap_or_else(|| "bread".into()),
            urgency: options.urgency,
            timeout: options.timeout,
        });
        Ok(())
    };
    bread.set("notify", lua.create_function(notify)?)?;

    let state = lua.create_table()?;
    let handle = shared.clone();
    let get = lua.create_function(move |lua, path: String| {
        let shared = handle.borrow();
        let found = bread_lua::lookup(&shared.state, &path);
        to_lua(lua, found.unwrap_or(&Value::Null))
    })?;
    state.set("get", get)?;
    for name in ["active_window", "active_workspace"] {
        let handle = shared.clone();
        let get = lua.create_function(move |lua, (): ()| {
            to_lua(lua, handle.borrow().state.get(name).unwrap_or(&Value::Null))
        })?;
        state.set(name, get)?;
    }
    bread.set("state", state)?;

    bread.set("fs", bread_lua::reading(lua, MAX_FILE)?)?;
    bread.set("machine", bread_lua::machine(lua)?)
}

/// The parts that only Knead has.
fn knead<'lua>(lua: &'lua Lua, shared: &Handle) -> mlua::Result<Table<'lua>> {
    let knead = lua.create_table()?;

    let handle = shared.clone();
    let set = move |lua: &Lua, values: Table| {
        let values: Map<String, Value> = lua.from_value(LuaValue::Table(values))?;
        let mut trial = Look::default();
        for (key, value) in &values {
            if !trial.set(key, value).map_err(fail)? {
                return Err(fail(format!("there is no setting called \"{key}\"")));
            }
        }
        handle.borrow_mut().effects.push(Effect::Set(values));
        Ok(())
    };
    knead.set("set", lua.create_function(set)?)?;

    let handle = shared.clone();
    let bind = move |lua: &Lua, spec: Table| {
        let run: Option<Function> = spec.raw_get("run")?;
        let entry = Value::Object(
            spec.pairs::<String, LuaValue>()
                .filter(|pair| !matches!(pair, Ok((key, _)) if key == "run"))
                .map(|pair| {
                    let (key, value) = pair?;
                    Ok((key, lua.from_value(value)?))
                })
                .collect::<mlua::Result<_>>()?,
        );
        let bind = match run {
            None => config::parse_bind(&entry, &config::default_mods()).map_err(fail)?,
            Some(_) if entry.get("action").is_some() => {
                return Err(fail("a bind needs either an action or run, not both"));
            }
            Some(run) => {
                let (mods, trigger) =
                    config::parse_keys(&entry, &config::default_mods()).map_err(fail)?;
                let key = lua.create_registry_value(run)?;
                Bind {
                    mods,
                    trigger,
                    repeat: config::repeats(&entry),
                    label: config::word(&entry, "label"),
                    category: config::word(&entry, "category"),
                    action: Action::Call(handle.borrow_mut().add(key, None, false)),
                }
            }
        };
        handle.borrow_mut().effects.push(Effect::Bind(bind));
        Ok(())
    };
    knead.set("bind", lua.create_function(bind)?)?;

    let handle = shared.clone();
    let rule = move |lua: &Lua, spec: Table| {
        let entry: Map<String, Value> = lua.from_value(LuaValue::Table(spec))?;
        let rule = knead_core::rules::Rule::parse(&entry).map_err(fail)?;
        handle.borrow_mut().effects.push(Effect::Rule(rule));
        Ok(())
    };
    knead.set("rule", lua.create_function(rule)?)?;

    let handle = shared.clone();
    let unbind = move |lua: &Lua, spec: LuaValue| {
        let entry: Value = lua.from_value(spec)?;
        let (mods, trigger) = config::parse_keys(&entry, &config::default_mods()).map_err(fail)?;
        let mut shared = handle.borrow_mut();
        shared.effects.push(Effect::Unbind(mods, trigger));
        Ok(())
    };
    knead.set("unbind", lua.create_function(unbind)?)?;

    let handle = shared.clone();
    let act = move |lua: &Lua, spec: Variadic<LuaValue>| {
        let Some(spec) = spec.into_iter().next() else {
            return Err(fail("act needs a table such as { action = \"float\" }"));
        };
        let entry: Value = lua.from_value(spec)?;
        let action = Action::deserialize(&entry).map_err(fail)?;
        handle.borrow_mut().effects.push(Effect::Act(action));
        Ok(())
    };
    knead.set("act", lua.create_function(act)?)?;
    knead.set("desk", desk(lua, shared)?)?;
    Ok(knead)
}

/// Desktops that no screen shows. What becomes of them is told by the events
/// `bread.knead.desk.opened`, `needs` and `closed`.
fn desk<'lua>(lua: &'lua Lua, shared: &Handle) -> mlua::Result<Table<'lua>> {
    let desk = lua.create_table()?;
    let ask = |handle: &Handle, request: Value| {
        let request = Request::deserialize(&request).map_err(fail)?;
        handle.borrow_mut().effects.push(Effect::Ask(request));
        Ok(())
    };

    let handle = shared.clone();
    let new = move |lua: &Lua, (name, options): (String, Option<Table>)| {
        let mut request = match options {
            Some(options) => lua.from_value(LuaValue::Table(options))?,
            None => Value::Object(Map::new()),
        };
        request["request"] = "open_desk".into();
        request["name"] = name.into();
        ask(&handle, request)
    };
    desk.set("new", lua.create_function(new)?)?;

    let handle = shared.clone();
    let run = move |_: &Lua, (name, command): (String, String)| {
        let exec = json!({ "request": "do", "action": "exec", "command": command });
        ask(
            &handle,
            json!({ "request": "in_desk", "name": name, "ask": exec }),
        )
    };
    desk.set("run", lua.create_function(run)?)?;

    let handle = shared.clone();
    let tell = move |lua: &Lua, (name, what): (String, LuaValue)| {
        let what: Value = lua.from_value(what)?;
        ask(
            &handle,
            json!({ "request": "in_desk", "name": name, "ask": what }),
        )
    };
    desk.set("tell", lua.create_function(tell)?)?;

    let handle = shared.clone();
    let close =
        move |_: &Lua, name: String| ask(&handle, json!({ "request": "close_desk", "name": name }));
    desk.set("close", lua.create_function(close)?)?;
    Ok(desk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn load(source: &str) -> Result<Runtime, String> {
        let state = json!({ "active_workspace": 3, "active_window": null });
        Runtime::from_source(source.as_bytes(), Path::new("/nonexistent"), state)
    }

    fn acts(runtime: &Runtime) -> Vec<String> {
        runtime
            .take()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Act(Action::Exec { command }) => Some(command),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn endless_scripts_are_stopped() {
        for source in [
            "while true do end",
            "while true do pcall(function() while true do end end) end",
            "local function f() pcall(f) while true do end end f()",
            "coroutine.wrap(function() while true do end end)()",
            "while true do coroutine.resume(coroutine.create(function() while true do end end)) end",
            "while true do xpcall(function() while true do end end, function() while true do end end) end",
        ] {
            let begun = Instant::now();
            let error = load(source).err().expect(source);
            assert!(begun.elapsed() < LOAD_TIME * 3, "{source}");
            assert!(error.contains("too long"), "{source}: {error}");
        }
    }

    #[test]
    fn greedy_scripts_are_stopped() {
        let error =
            load("local t = {} while true do t[#t + 1] = ('x'):rep(1000000) .. #t end").err();
        assert_eq!(error.as_deref(), Some("used too much memory"));
    }

    #[test]
    fn an_endless_handler_is_turned_off_but_others_go_on() {
        let runtime = load(
            "bread.on('a', function() while true do end end)
             bread.on('a', function() bread.exec('fine') end)",
        )
        .unwrap();
        let errors = runtime.fire("a", &Value::Null, Value::Null);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].ends_with("turned off"), "{}", errors[0]);
        assert_eq!(acts(&runtime), ["fine"]);
        assert!(runtime.fire("a", &Value::Null, Value::Null).is_empty());
    }

    #[test]
    fn a_coroutine_from_earlier_is_still_limited() {
        let runtime =
            load("bread.spawn(function() bread.wait('go') while true do end end)").unwrap();
        let errors = runtime.fire("go", &Value::Null, Value::Null);
        assert!(errors[0].contains("too long"), "{errors:?}");
    }

    #[test]
    fn mistakes_name_the_line() {
        let error = load("\nlocal x = = 1").err().unwrap();
        assert!(error.contains("init.lua:2:"), "{error}");
        let error = load("\n\nbread.knead.set({ gaps_inn = 4 })").err().unwrap();
        assert!(error.contains("gaps_inn"), "{error}");
        assert!(load("bread.knead.set({ rounding = 'big' })").is_err());
        assert!(load("bread.knead.act({ action = 'fly' })").is_err());
        assert!(load("bread.knead.bind({ key = 'A' })").is_err());
    }

    #[test]
    fn scripts_cannot_start_programs_directly() {
        load("assert(io == nil and os.execute == nil and os.exit == nil and debug == nil)")
            .unwrap();
        assert!(load("package.loadlib('libc.so.6', '*')").is_err());
    }

    #[test]
    fn replaced_functions_still_behave() {
        load(
            "local ok, a, b = xpcall(function(x) return x, nil end, print, 5)
             assert(ok and a == 5 and b == nil)
             local ok, e = xpcall(error, function(e) return e .. '!' end, 'no')
             assert(not ok and e == 'no!')
             assert(setmetatable({}, { __index = { x = 1 } }).x == 1)",
        )
        .unwrap();
        assert!(load("setmetatable({}, { __gc = function() end })").is_err());
    }

    #[test]
    fn settings_and_binds_become_effects() {
        let runtime = load(
            "bread.knead.set({ gaps_out = 4, spring = { stiffness = 300 } })
             bread.knead.bind({ key = 'A', mods = {}, action = 'focus', workspace = 2 })
             bread.knead.bind({ key = 'B', run = function() bread.exec('ran') end })",
        )
        .unwrap();
        let effects = runtime.take();
        assert!(matches!(&effects[0], Effect::Set(s) if s["gaps_out"] == 4));
        assert!(matches!(&effects[1], Effect::Bind(b) if b.mods == Mods::default()));
        let Effect::Bind(Bind {
            action: Action::Call(id),
            mods,
            ..
        }) = effects[2]
        else {
            panic!("{effects:?}");
        };
        assert!(mods.logo);
        runtime.call(id, Value::Null).unwrap();
        assert_eq!(acts(&runtime), ["ran"]);
    }

    #[test]
    fn events_carry_data_and_state() {
        let runtime = load(
            "assert(bread.state.active_workspace() == 3)
             assert(bread.state.active_window() == nil)
             bread.once('bread.knead.window.*', function(e)
                 bread.exec(e.event .. ' ' .. e.data.class .. ' ' .. bread.state.get('a.b'))
             end)",
        )
        .unwrap();
        assert!(runtime.listens("bread.knead.window.opened"));
        assert!(!runtime.listens("bread.knead.workspace.changed"));
        let data = json!({ "class": "kitty" });
        let state = json!({ "a": { "b": 7 } });
        runtime.fire("bread.knead.window.opened", &data, state);
        assert_eq!(acts(&runtime), ["bread.knead.window.opened kitty 7"]);
        assert!(!runtime.listens("bread.knead.window.opened"));
    }

    #[test]
    fn waiting_can_time_out() {
        let runtime = load(
            "bread.spawn(function()
                 bread.exec(tostring(bread.wait('never', { timeout = 20 })))
             end)",
        )
        .unwrap();
        let Effect::Timer { id, repeat, .. } = runtime.take()[0] else {
            panic!("no timer");
        };
        assert!(!repeat);
        runtime.call(id, Value::Null).unwrap();
        assert_eq!(acts(&runtime), ["nil"]);
        assert!(!runtime.listens("never"));
    }

    /// The script that breadd and its module host have to pass as well.
    #[test]
    fn the_shared_api_is_the_same_as_in_breadd() {
        let runtime = load(bread_lua::SAME).unwrap();
        // Timers by when they are due, in a time of our own.
        let mut timers: Vec<(Duration, u64, Option<Duration>)> = Vec::new();
        let mut now = Duration::ZERO;
        for _ in 0..500 {
            for effect in runtime.take() {
                match effect {
                    Effect::Timer { id, delay, repeat } => {
                        timers.push((now + delay, id, repeat.then_some(delay)));
                    }
                    Effect::Cancel(id) => timers.retain(|t| t.1 != id),
                    Effect::Emit { event, data } if event == "bread.same.done" => {
                        assert_eq!(data["count"], 0, "{}", data["failed"]);
                        return;
                    }
                    Effect::Emit { event, data } => {
                        let errors = runtime.fire(&event, &data, Value::Null);
                        assert!(errors.is_empty(), "{errors:?}");
                    }
                    other => panic!("{other:?}"),
                }
            }
            timers.sort();
            if timers.is_empty() {
                continue;
            }
            let (due, id, again) = timers.remove(0);
            now = due;
            if let Some(delay) = again {
                timers.push((now + delay, id, again));
            }
            runtime.call(id, Value::Null).unwrap();
        }
        panic!("it never finished");
    }

    #[test]
    fn what_belongs_in_breadd_is_said_so() {
        let error = load("bread.widget.register({})").err().unwrap();
        assert!(error.contains("init.lua:1:"), "{error}");
        assert!(error.ends_with("belongs in ~/.config/bread"), "{error}");
    }
}
