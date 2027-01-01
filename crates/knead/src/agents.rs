//! Desktops for agents and scripts, inside this Knead. Each is a [`Knead`] of
//! its own on a thread of its own, with its own windows, pointer, keyboard,
//! clipboard, sockets and D-Bus. No screen shows it.
//!
//! This keeps the two from getting in each other's way by accident. It is not
//! a sandbox: what runs there may do whatever the user may.

use std::{
    io::{BufRead, BufReader},
    os::{
        fd::AsRawFd,
        unix::{fs::DirBuilderExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use knead_ipc::{Hold, Reply, Request};
use knead_render::Shared;
use serde_json::{Value, json};
use smithay::reexports::{
    calloop::{EventLoop, Interest, Mode, PostAction, channel, generic::Generic},
    wayland_server::Display,
};
use tracing::{info, warn};

use crate::{
    ipc::send,
    state::{Home, Knead},
    visit::Deed,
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
    locked: bool,
    hold: Option<Hold>,
    /// Goes up with everything that is drawn.
    pub turn: u64,
    /// The user is here, and sees every frame.
    pub shown: bool,
    /// The mouse buttons the user holds.
    pub buttons: Vec<u32>,
    news: channel::Sender<News>,
    bus: Bus,
    /// The desktop's own XDG and browser profile directories. Keeping these
    /// away from the user's home stops browsers and Electron apps from sharing
    /// the user's profiles, which have no keyring here to unlock them.
    profiles: Profiles,
}

pub enum Order {
    Lock(bool),
    Hold(Option<Hold>),
    /// From the user, with where the reply goes.
    Ask(Request, Option<UnixStream>),
    /// The user comes, with this keyboard layout, or leaves.
    Show(bool, Option<String>),
    Do(Deed),
    Close,
}

/// What a desktop tells the user's Knead.
pub enum News {
    Ready(Result<Env, String>),
    /// Something the user is asked for, and who waits for the answer.
    Needs(String, UnixStream),
    /// How it looks now, for a user who is there.
    Frame(Shared),
}

/// What programs need to be told to open there.
type Env = Vec<(&'static str, String)>;

struct Need {
    id: u64,
    text: String,
    asker: UnixStream,
}

/// One of them, as the user's Knead sees it.
pub struct Desk {
    name: String,
    size: (i32, i32),
    scale: f64,
    /// Nothing until it is ready.
    env: Option<Env>,
    hold: Option<Hold>,
    /// The first one is on show.
    needs: Vec<Need>,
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

struct Profiles {
    socket: PathBuf,
    config: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    state: PathBuf,
    breadweb: PathBuf,
}

impl Profiles {
    fn start(name: &str) -> Result<Self> {
        let at =
            |end: &str| Ok::<_, anyhow::Error>(runtime_dir()?.join(format!("desk-{name}.{end}")));
        let profiles = Self {
            socket: control_socket(name)?,
            config: at("config")?,
            data: at("data")?,
            cache: at("cache")?,
            state: at("state")?,
            breadweb: at("breadweb")?,
        };
        profiles.clear();
        for path in profiles.paths() {
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder
                .create(path)
                .with_context(|| format!("could not make {}", path.display()))?;
        }
        Ok(profiles)
    }

    fn paths(&self) -> [&Path; 5] {
        [
            &self.config,
            &self.data,
            &self.cache,
            &self.state,
            &self.breadweb,
        ]
    }

    fn clear(&self) {
        // Nothing that still carries this desktop's socket may keep writing
        // into the directories while they are removed.
        end_programs(&self.socket);
        for path in self.paths() {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "XDG_CONFIG_HOME",
                self.config.to_string_lossy().into_owned(),
            ),
            ("XDG_DATA_HOME", self.data.to_string_lossy().into_owned()),
            ("XDG_CACHE_HOME", self.cache.to_string_lossy().into_owned()),
            ("XDG_STATE_HOME", self.state.to_string_lossy().into_owned()),
            (
                "BREADWEB_PROFILE",
                self.breadweb.to_string_lossy().into_owned(),
            ),
        ]
    }
}

impl Drop for Profiles {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Hidden {
    pub fn new(name: &str, news: channel::Sender<News>) -> Result<Self> {
        let profiles = Profiles::start(name)?;
        Ok(Self {
            name: name.to_owned(),
            locked: false,
            hold: None,
            turn: 0,
            shown: false,
            buttons: Vec::new(),
            news,
            bus: Bus::start(name)?,
            profiles,
        })
    }
}

/// The whole life of one desktop, on its own thread.
fn live(plan: Plan, orders: channel::Channel<Order>, news: &channel::Sender<News>) {
    let start = || -> Result<_> {
        let events: EventLoop<Knead> = EventLoop::try_new()?;
        let mut state = Knead::new(
            &events,
            Display::new()?,
            Home::Hidden(plan, news.clone()),
            false,
        )?;
        state.listen_for_x11();
        events
            .handle()
            .insert_source(orders, |event, (), state| {
                state.watch.woke(crate::slow::Why::Agents);
                match event {
                    channel::Event::Msg(Order::Lock(on)) => state.change_hold(|h| h.locked = on),
                    channel::Event::Msg(Order::Hold(hold)) => state.change_hold(|h| h.hold = hold),
                    channel::Event::Msg(Order::Ask(request, asker)) => {
                        let reply = state.carry_out(request);
                        answer(asker.as_ref(), &reply);
                    }
                    channel::Event::Msg(Order::Show(on, keys)) => state.show_frames(on, keys),
                    channel::Event::Msg(Order::Do(deed)) => state.do_here(deed),
                    channel::Event::Msg(Order::Close) | channel::Event::Closed => {
                        state.signal.stop()
                    }
                }
            })
            .map_err(|e| anyhow!("{e}"))?;
        Ok((events, state))
    };
    let (mut events, mut state) = match start() {
        Ok(both) => both,
        Err(error) => {
            let _ = news.send(News::Ready(Err(format!("{error:#}"))));
            return;
        }
    };
    let _ = news.send(News::Ready(Ok(state.env_for_apps())));
    if let Err(error) = events.run(None, &mut state, Knead::after_events) {
        warn!("a desktop stopped: {error}");
    }
    state.end_x11();
    end_programs(state.control_path());
}

/// End what was started there, also what has no window. They all carry the
/// name of its control socket. Wait a bounded time after SIGTERM, then kill
/// what remains and wait a bounded time again before the caller removes their
/// profile directories.
fn end_programs(socket: &Path) {
    let pids = marked_programs(socket);
    if pids.is_empty() {
        return;
    }
    for pid in pids {
        // SAFETY: this only sends a signal.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if marked_programs(socket).is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let pids = marked_programs(socket);
        if pids.is_empty() {
            return;
        }
        for pid in pids {
            // SAFETY: this only sends a signal.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn marked_programs(socket: &Path) -> Vec<i32> {
    let mark = format!("KNEAD_SOCKET={}", socket.display()).into_bytes();
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = entry.file_name().to_str().and_then(|n| n.parse().ok());
        let Some(pid) = pid.filter(|p: &i32| *p as u32 != std::process::id()) else {
            continue;
        };
        let env = std::fs::read(entry.path().join("environ")).unwrap_or_default();
        if env.split(|b| *b == 0).any(|e| e == mark) {
            pids.push(pid);
        }
    }
    pids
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
            env.extend(hidden.profiles.env());
        }
        env
    }

    /// Nothing may be done or seen here for now.
    pub fn paused(&self) -> bool {
        self.why_paused().is_some()
    }

    pub fn why_paused(&self) -> Option<&'static str> {
        let hidden = self.hidden.as_ref()?;
        match hidden.hold {
            _ if hidden.locked => Some("paused while the user's screen is locked"),
            Some(Hold::Paused) => Some("paused by the user"),
            Some(Hold::Taken) => Some("the user has taken over for now"),
            None => None,
        }
    }

    /// Pass a question on to the user, whose answer goes to `asker`.
    pub fn need_user(&self, text: String, asker: UnixStream) {
        if let Some(hidden) = &self.hidden {
            let _ = hidden.news.send(News::Needs(text, asker));
        }
    }

    pub fn send_frame(&self, frame: Shared) {
        if let Some(hidden) = &self.hidden {
            let _ = hidden.news.send(News::Frame(frame));
        }
    }

    fn change_hold(&mut self, change: impl FnOnce(&mut Hidden)) {
        if let Some(hidden) = &mut self.hidden {
            change(hidden);
        }
        // Whoever asked for a picture in the meantime gets it now.
        if !self.paused() {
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
        asker: Option<UnixStream>,
    ) {
        let (size, scale) = (size.unwrap_or(USUAL_SIZE), scale.unwrap_or(1.0));
        if let Err(why) = self.check_desk(name, size, scale) {
            return answer(asker.as_ref(), &Reply::failed(why));
        }
        let plan = Plan {
            name: name.to_owned(),
            size: (size.0 as i32, size.1 as i32),
            scale,
            node: self.gfx.dmabuf_formats().1,
        };
        // Only fails if there is no room for a thread, which ends the call too.
        if let Err(why) = self.start_desk(plan, asker) {
            warn!("no desktop: {why}");
        }
    }

    fn check_desk(&self, name: &str, size: (u32, u32), scale: f64) -> Result<(), String> {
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
        if ![size.0, size.1].iter().all(|n| (200..=7680).contains(n)) {
            return Err("a side is from 200 to 7680 pixels".into());
        }
        if !(0.5..=4.0).contains(&scale) {
            return Err("the scale is from 0.5 to 4".into());
        }
        Ok(())
    }

    fn start_desk(&mut self, plan: Plan, mut asker: Option<UnixStream>) -> Result<(), String> {
        let (orders, told) = channel::channel();
        let (tell, news) = channel::channel();
        let of = plan.name.clone();
        self.handle
            .insert_source(news, move |event, (), state| {
                state.watch.woke(crate::slow::Why::Agents);
                match event {
                    channel::Event::Msg(News::Ready(made)) => {
                        state.desk_ready(&of, made, asker.take().as_ref());
                    }
                    channel::Event::Msg(News::Needs(text, asker)) => {
                        state.desk_needs(&of, text, asker);
                    }
                    channel::Event::Msg(News::Frame(frame)) => state.visit_drew(&of, frame),
                    // The thread has ended, whatever the reason.
                    channel::Event::Closed => state.desk_gone(&of),
                }
            })
            .map_err(|e| e.to_string())?;
        let (name, size, scale) = (plan.name.clone(), plan.size, plan.scale);
        let thread = std::thread::Builder::new()
            .name(socket_name(&name))
            .spawn(move || live(plan, told, &tell))
            .map_err(|e| e.to_string())?;
        // It may be locked by the time this one is ready.
        let _ = orders.send(Order::Lock(self.locked()));
        self.desks.push(Desk {
            name,
            size,
            scale,
            env: None,
            hold: None,
            needs: Vec::new(),
            orders,
            thread: Some(thread),
        });
        Ok(())
    }

    fn desk_ready(&mut self, name: &str, made: Result<Env, String>, asker: Option<&UnixStream>) {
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
        answer(asker, &reply);
        self.scripts.dirty = true;
        if reply.ok {
            self.tell_of_desk("bread.knead.desk.opened", &json!({ "name": name }));
        }
    }

    fn desk_gone(&mut self, name: &str) {
        info!("the desktop called {name} is gone");
        self.desks.retain(|d| d.name != name);
        self.scripts.dirty = true;
        if self.visit.as_ref().is_some_and(|v| v.name == name) {
            self.leave_desk();
        }
        self.tell_of_desk("bread.knead.desk.closed", &json!({ "name": name }));
    }

    fn desk_needs(&mut self, name: &str, text: String, asker: UnixStream) {
        let id = self.uptime().as_nanos() as u64;
        let watching = asker.try_clone();
        if let Some(desk) = self.desks.iter_mut().find(|d| d.name == name) {
            desk.needs.push(Need {
                id,
                text: text.clone(),
                asker,
            });
            if let Ok(stream) = watching {
                self.mind_asker(name.to_owned(), id, stream);
            }
            self.scripts.dirty = true;
            self.tell_of_desk(
                "bread.knead.desk.needs",
                &json!({ "name": name, "text": text }),
            );
        }
    }

    /// Take a question back if whoever asked is gone.
    fn mind_asker(&self, name: String, id: u64, stream: UnixStream) {
        let source = Generic::new(stream, Interest::READ, Mode::Edge);
        let added = self.handle.insert_source(source, move |_, stream, state| {
            state.watch.woke(crate::slow::Why::Agents);
            let mut byte = [0_u8; 1];
            let flags = libc::MSG_PEEK | libc::MSG_DONTWAIT;
            // SAFETY: the buffer is as long as is said, and the socket is open.
            let read =
                unsafe { libc::recv(stream.as_raw_fd(), byte.as_mut_ptr().cast(), 1, flags) };
            if read != 0 {
                return Ok(PostAction::Continue);
            }
            if let Some(desk) = state.desks.iter_mut().find(|d| d.name == name) {
                desk.needs.retain(|n| n.id != id);
                state.scripts.dirty = true;
            }
            Ok(PostAction::Remove)
        });
        if let Err(error) = added {
            warn!("a question will stay if nobody waits for it: {error}");
        }
    }

    /// Scripts hear of it, and what they ask for in return is done at once.
    fn tell_of_desk(&mut self, event: &str, data: &Value) {
        self.fire(event, data);
        self.run_effects();
    }

    fn desk_called(&mut self, name: &str) -> Result<&mut Desk, String> {
        let desk = self.desks.iter_mut().find(|d| d.name == name);
        desk.ok_or_else(|| format!("there is no desktop called \"{name}\""))
    }

    pub fn close_desk(&mut self, name: &str) -> Result<(), String> {
        let desk = self.desk_called(name)?;
        desk.orders.send(Order::Close).map_err(|e| e.to_string())
    }

    pub fn desk_size(&mut self, name: &str) -> Result<(i32, i32), String> {
        let desk = self.desk_called(name)?;
        if desk.env.is_none() {
            return Err("it is not ready yet".into());
        }
        Ok(desk.size)
    }

    pub fn order_desk(&self, name: &str, order: Order) {
        if let Some(desk) = self.desks.iter().find(|d| d.name == name) {
            let _ = desk.orders.send(order);
        }
    }

    pub fn hold_desk(&mut self, name: &str, hold: Option<Hold>) -> Result<(), String> {
        // Two cannot use it at once.
        if hold != Some(Hold::Taken) && self.visit.as_ref().is_some_and(|v| v.name == name) {
            self.leave_desk();
        }
        let desk = self.desk_called(name)?;
        desk.hold = hold;
        let told = desk.orders.send(Order::Hold(hold));
        self.scripts.dirty = true;
        told.map_err(|e| e.to_string())
    }

    pub fn answer_desk(&mut self, name: &str, yes: bool) -> Result<(), String> {
        let desk = self.desk_called(name)?;
        if desk.needs.is_empty() {
            return Err("it did not ask for anything".into());
        }
        let asker = desk.needs.remove(0).asker;
        let reply = if yes {
            Reply::done(None)
        } else {
            Reply::failed("the user said no")
        };
        answer(Some(&asker), &reply);
        self.scripts.dirty = true;
        Ok(())
    }

    /// Do something in a desktop as the user. It also works right after asking
    /// for one, and then happens as soon as that is ready.
    pub fn in_desk(&mut self, name: &str, request: Request, asker: Option<UnixStream>) {
        match self.desk_called(name) {
            Ok(desk) => {
                let _ = desk.orders.send(Order::Ask(request, asker));
            }
            Err(why) => answer(asker.as_ref(), &Reply::failed(why)),
        }
    }

    /// A script asks for something that is about desktops.
    pub fn script_asks(&mut self, request: Request) {
        match request {
            Request::OpenDesk { name, size, scale } => self.open_desk(&name, size, scale, None),
            Request::InDesk { name, ask } => self.in_desk(&name, *ask, None),
            other => {
                let reply = self.carry_out(other);
                answer(None, &reply);
            }
        }
    }

    /// The user's screen was locked or unlocked.
    pub fn pause_desks(&self) {
        for desk in &self.desks {
            let _ = desk.orders.send(Order::Lock(self.locked()));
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

    /// Without what only somebody who starts programs there needs.
    pub fn list_desks(&self) -> Value {
        let ready = self.desks.iter().filter(|d| d.env.is_some());
        ready
            .map(|d| {
                json!({ "name": d.name, "size": d.size, "hold": d.hold,
                    "needs": d.needs.first().map(|n| &n.text) })
            })
            .collect()
    }

    pub fn describe_desks(&self) -> Value {
        let ready = self.desks.iter().filter(|d| d.env.is_some());
        ready.map(Desk::describe).collect()
    }
}

/// Scripts have nobody waiting, so for them only a failure is told.
fn answer(asker: Option<&UnixStream>, reply: &Reply) {
    match asker {
        Some(asker) => {
            let _ = send(&mut &*asker, reply);
        }
        None if !reply.ok => {
            warn!("script: {}", reply.error.as_deref().unwrap_or("it failed"));
        }
        None => {}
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
