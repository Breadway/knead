//! Desktops for agents and scripts, inside this Knead. Each is a [`Knead`] of
//! its own on a thread of its own, with its own windows, pointer, keyboard,
//! clipboard, sockets and D-Bus. No screen shows it.
//!
//! This keeps the two from getting in each other's way by accident. It is not
//! a sandbox: what runs there may do whatever the user may.

use std::{
    io::{BufRead, BufReader},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::JoinHandle,
};

use anyhow::{Context, Result, anyhow, ensure};
use knead_ipc::Reply;
use serde_json::{Value, json};
use smithay::reexports::{
    calloop::{EventLoop, channel},
    wayland_server::Display,
};
use tracing::{info, warn};

use crate::{
    ipc::send,
    state::{Home, Knead},
};

/// More than this is a script gone wrong.
const MOST: usize = 8;
const USUAL_SIZE: (u32, u32) = (1920, 1200);

/// What to make.
#[derive(Clone)]
pub struct Plan {
    pub name: String,
    pub size: (i32, i32),
    pub scale: f64,
    /// The graphics chip to draw with.
    pub node: Option<u64>,
}

/// What a hidden desktop knows about itself.
pub struct Hidden {
    pub name: String,
    /// The user's screen is locked, so nothing may be done or seen here.
    pub paused: bool,
    bus: Bus,
}

enum Order {
    Pause(bool),
    Close,
}

/// What programs need to be told to open there.
type Env = Vec<(&'static str, String)>;

/// One of them, as the user's Knead sees it.
pub struct Desk {
    name: String,
    size: (i32, i32),
    scale: f64,
    /// Nothing until it is ready.
    env: Option<Env>,
    orders: channel::Sender<Order>,
    thread: Option<JoinHandle<()>>,
}

fn check_name(name: &str) -> Result<(), String> {
    let fits = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || name.len() > 32 || !name.chars().all(fits) {
        return Err("a name is up to 32 letters, digits, - and _".into());
    }
    Ok(())
}

/// The Wayland socket. Neither it nor the control socket looks like that of a
/// real desktop, since some programs take the first one they find.
pub fn socket_name(name: &str) -> String {
    format!("desk-{name}")
}

fn runtime_dir() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    Ok(PathBuf::from(dir))
}

pub fn control_socket(name: &str) -> Result<PathBuf> {
    Ok(runtime_dir()?.join(format!("{}.sock", socket_name(name))))
}

/// A D-Bus of its own. On the user's one, an app that is already open would
/// put its new window on the user's desktop. It starts no services.
struct Bus {
    child: Option<Child>,
    config: PathBuf,
    socket: PathBuf,
}

impl Bus {
    fn start(name: &str) -> Result<Self> {
        let at =
            |end: &str| Ok::<_, anyhow::Error>(runtime_dir()?.join(format!("desk-{name}.{end}")));
        let mut bus = Self {
            child: None,
            config: at("conf")?,
            socket: at("bus")?,
        };
        bus.clear();
        std::fs::write(
            &bus.config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>{}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                bus.address()
            ),
        )?;
        let mut command = Command::new("dbus-daemon");
        command
            .arg("--nofork")
            .arg("--nopidfile")
            .arg("--print-address")
            .arg(format!("--config-file={}", bus.config.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        // SAFETY: it only changes the new process, and may be called between
        // fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = command.spawn().context("could not start dbus-daemon")?;
        let said = child.stdout.take();
        bus.child = Some(child);
        // It says where it is once apps can reach it.
        let mut line = String::new();
        BufReader::new(said.context("dbus-daemon says nothing")?).read_line(&mut line)?;
        ensure!(!line.trim().is_empty(), "dbus-daemon did not start");
        Ok(bus)
    }

    fn address(&self) -> String {
        format!("unix:path={}", self.socket.display())
    }

    fn clear(&self) {
        let _ = std::fs::remove_file(&self.config);
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.clear();
    }
}

impl Hidden {
    pub fn new(name: &str) -> Result<Self> {
        Ok(Self {
            name: name.to_owned(),
            paused: false,
            bus: Bus::start(name)?,
        })
    }
}

/// The whole life of one desktop, on its own thread.
fn live(plan: Plan, orders: channel::Channel<Order>, ready: &channel::Sender<Result<Env, String>>) {
    let start = || -> Result<_> {
        let events: EventLoop<Knead> = EventLoop::try_new()?;
        let mut state = Knead::new(&events, Display::new()?, Home::Hidden(plan), false)?;
        state.listen_for_x11();
        events
            .handle()
            .insert_source(orders, |event, (), state| match event {
                channel::Event::Msg(Order::Pause(on)) => state.pause(on),
                channel::Event::Msg(Order::Close) | channel::Event::Closed => state.signal.stop(),
            })
            .map_err(|e| anyhow!("{e}"))?;
        Ok((events, state))
    };
    let (mut events, mut state) = match start() {
        Ok(both) => both,
        Err(error) => {
            let _ = ready.send(Err(format!("{error:#}")));
            return;
        }
    };
    let _ = ready.send(Ok(state.env_for_apps()));
    if let Err(error) = events.run(None, &mut state, Knead::after_events) {
        warn!("a desktop stopped: {error}");
    }
    state.end_x11();
    end_programs(state.control_path());
}

/// End what was started there, also what has no window. They all carry the
/// name of its control socket.
fn end_programs(socket: &Path) {
    let mark = format!("KNEAD_SOCKET={}", socket.display()).into_bytes();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = entry.file_name().to_str().and_then(|n| n.parse().ok());
        let Some(pid) = pid.filter(|p: &i32| *p as u32 != std::process::id()) else {
            continue;
        };
        let env = std::fs::read(entry.path().join("environ")).unwrap_or_default();
        if env.split(|b| *b == 0).any(|e| e == mark) {
            // SAFETY: this only sends a signal.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

impl Knead {
    /// What programs need to be told to open here.
    pub fn env_for_apps(&self) -> Env {
        let mut env = vec![
            (
                "WAYLAND_DISPLAY",
                self.socket.to_string_lossy().into_owned(),
            ),
            ("KNEAD_SOCKET", self.control_path().display().to_string()),
            ("XDG_CURRENT_DESKTOP", "Knead".into()),
            ("XDG_SESSION_TYPE", "wayland".into()),
            ("DISPLAY", self.x11_display()),
        ];
        if let Some(hidden) = &self.hidden {
            env.push(("KNEAD_DESK", hidden.name.clone()));
            env.push(("DBUS_SESSION_BUS_ADDRESS", hidden.bus.address()));
        }
        env
    }

    /// Nothing may be done or seen here for now.
    pub fn paused(&self) -> bool {
        self.hidden.as_ref().is_some_and(|h| h.paused)
    }

    fn pause(&mut self, on: bool) {
        if let Some(hidden) = &mut self.hidden {
            hidden.paused = on;
        }
        // Whoever asked for a picture in the meantime gets it now.
        if !on {
            self.queue_redraw();
        }
    }

    // From here on it is the user's Knead.

    /// Make a desktop, and answer `asker` once it can be used. Making one
    /// takes longer than a frame, so nothing waits for it here.
    pub fn open_desk(
        &mut self,
        name: &str,
        size: Option<(u32, u32)>,
        scale: Option<f64>,
        asker: UnixStream,
    ) {
        if let Err(why) = self.start_desk(name, size, scale, &asker) {
            let _ = send(&mut &asker, &Reply::failed(why));
        }
    }

    fn start_desk(
        &mut self,
        name: &str,
        size: Option<(u32, u32)>,
        scale: Option<f64>,
        asker: &UnixStream,
    ) -> Result<(), String> {
        check_name(name)?;
        if self.hidden.is_some() {
            return Err("this is such a desktop already".into());
        }
        if self.desks.iter().any(|d| d.name == name) {
            return Err(format!("there is a desktop called \"{name}\" already"));
        }
        if self.desks.len() >= MOST {
            return Err(format!("there are {MOST} desktops already"));
        }
        let (w, h) = size.unwrap_or(USUAL_SIZE);
        let scale = scale.unwrap_or(1.0);
        if !(200..=7680).contains(&w) || !(200..=7680).contains(&h) {
            return Err("a side is from 200 to 7680 pixels".into());
        }
        if !(0.5..=4.0).contains(&scale) {
            return Err("the scale is from 0.5 to 4".into());
        }
        let plan = Plan {
            name: name.to_owned(),
            size: (w as i32, h as i32),
            scale,
            node: self.gfx.dmabuf_formats().1,
        };
        let asker = asker.try_clone().map_err(|e| e.to_string())?;
        let (orders, told) = channel::channel();
        let (ready, news) = channel::channel();
        let of = name.to_owned();
        self.handle
            .insert_source(news, move |event, (), state| match event {
                channel::Event::Msg(made) => state.desk_ready(&of, made, &asker),
                // The thread has ended, whatever the reason.
                channel::Event::Closed => state.desk_gone(&of),
            })
            .map_err(|e| e.to_string())?;
        let (size, scale) = (plan.size, plan.scale);
        let thread = std::thread::Builder::new()
            .name(socket_name(name))
            .spawn(move || live(plan, told, &ready))
            .map_err(|e| e.to_string())?;
        self.desks.push(Desk {
            name: name.to_owned(),
            size,
            scale,
            env: None,
            orders,
            thread: Some(thread),
        });
        Ok(())
    }

    fn desk_ready(&mut self, name: &str, made: Result<Env, String>, asker: &UnixStream) {
        let reply = match made {
            Ok(env) => {
                info!("a desktop called {name} was opened");
                let desk = self.desks.iter_mut().find(|d| d.name == name);
                Reply::done(desk.map(|desk| {
                    desk.env = Some(env);
                    desk.describe()
                }))
            }
            Err(why) => Reply::failed(why),
        };
        let _ = send(&mut &*asker, &reply);
        self.scripts.dirty = true;
    }

    fn desk_gone(&mut self, name: &str) {
        info!("the desktop called {name} is gone");
        self.desks.retain(|d| d.name != name);
        self.scripts.dirty = true;
    }

    pub fn close_desk(&mut self, name: &str) -> Result<(), String> {
        let desk = self.desks.iter().find(|d| d.name == name);
        let desk = desk.ok_or_else(|| format!("there is no desktop called \"{name}\""))?;
        desk.orders.send(Order::Close).map_err(|e| e.to_string())
    }

    /// The user's screen was locked or unlocked.
    pub fn pause_desks(&self) {
        for desk in &self.desks {
            let _ = desk.orders.send(Order::Pause(self.locked()));
        }
    }

    /// Before Knead ends, so that nothing of them is left behind.
    pub fn close_desks(&mut self) {
        let mut desks = std::mem::take(&mut self.desks);
        for desk in &desks {
            let _ = desk.orders.send(Order::Close);
        }
        for thread in desks.iter_mut().filter_map(|d| d.thread.take()) {
            let _ = thread.join();
        }
    }

    pub fn desk_names(&self) -> Vec<&str> {
        let ready = self.desks.iter().filter(|d| d.env.is_some());
        ready.map(|d| d.name.as_str()).collect()
    }

    pub fn describe_desks(&self) -> Value {
        let ready = self.desks.iter().filter(|d| d.env.is_some());
        ready.map(Desk::describe).collect()
    }
}

impl Desk {
    fn describe(&self) -> Value {
        let env: serde_json::Map<String, Value> = self
            .env
            .iter()
            .flatten()
            .map(|(key, value)| ((*key).to_owned(), json!(value)))
            .collect();
        json!({ "name": self.name, "size": self.size, "scale": self.scale, "env": env })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_in_a_path() {
        assert!(check_name("test-1_b").is_ok());
        for bad in ["", "../x", "a b", "a/b", "é", &"x".repeat(33)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sockets_do_not_look_like_a_real_desktop() {
        assert!(!socket_name("a").starts_with("wayland-"));
        assert!(!socket_name("a").starts_with("knead-"));
    }
}
