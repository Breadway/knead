//! The control socket. It lives in the user's private runtime directory and
//! only its owner can open it.

use std::{
    ffi::OsStr,
    fs::Permissions,
    io::{ErrorKind, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener, net::UnixStream},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow};
use knead_core::{
    Rect, WindowId, World,
    config::{self, Trigger},
};
use knead_ipc::{Event, MAX_LINE, Reply, Request};
use serde_json::{Value, json};
use smithay::{
    output::Output,
    reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic},
};
use tracing::warn;

use crate::{layers::Layers, state::Knead};

pub struct IpcServer {
    path: PathBuf,
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl IpcServer {
    /// Where it is for a Knead with this Wayland socket.
    pub fn path_for(name: &OsStr) -> Result<PathBuf> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        Ok(Path::new(&dir).join(format!("knead-{}.sock", name.display())))
    }

    /// `path` is named after our Wayland socket. The lock of that means no other
    /// Knead is using it, so a file left behind by a crash is safe to replace.
    pub fn start(handle: &LoopHandle<'static, Knead>, path: PathBuf) -> Result<Self> {
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("could not create {}", path.display()))?;
        std::fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                |_, listener, state| {
                    state.watch.woke(crate::slow::Why::Control);
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => connect(&state.handle, stream),
                            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(e) => {
                                warn!("control socket: {e}");
                                break;
                            }
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| anyhow!("{e}"))?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Whether the program at the other end is kept in a sandbox, which this
/// socket would be a way out of.
fn sandboxed(stream: &UnixStream) -> bool {
    let Ok(peer) = rustix::net::sockopt::socket_peercred(stream) else {
        return true;
    };
    let pid = peer.pid.as_raw_nonzero();
    let groups = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
    Path::new(&format!("/proc/{pid}/root/.flatpak-info")).exists() || groups.contains("/snap.")
}

fn connect(handle: &LoopHandle<'static, Knead>, stream: UnixStream) {
    if sandboxed(&stream) {
        warn!("control socket: refused an app in a sandbox");
        return;
    }
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut pending = Vec::new();
    let added = handle.insert_source(
        Generic::new(stream, Interest::READ, Mode::Level),
        move |_, stream, state| {
            state.watch.woke(crate::slow::Why::Control);
            Ok(serve(&mut &**stream, &mut pending, state))
        },
    );
    if let Err(error) = added {
        warn!("control socket: {error}");
    }
}

fn serve(stream: &mut &UnixStream, pending: &mut Vec<u8>, state: &mut Knead) -> PostAction {
    let mut chunk = [0; 4096];
    match stream.read(&mut chunk) {
        Ok(0) => return PostAction::Remove,
        Ok(n) => pending.extend_from_slice(&chunk[..n]),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            return PostAction::Continue;
        }
        Err(_) => return PostAction::Remove,
    }
    while let Some(end) = pending.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = pending.drain(..=end).collect();
        let reply = match serde_json::from_slice::<Request>(&line) {
            Ok(Request::Subscribe) if !state.locked() => {
                let reply = Reply::done(Some(state.describe()));
                if send(stream, &reply).is_err() {
                    return PostAction::Remove;
                }
                if let Ok(copy) = stream.try_clone() {
                    state.subscribers.push(copy);
                }
                continue;
            }
            // Answered once it is made.
            Ok(Request::OpenDesk { name, size, scale }) if state.may_open_desks() => {
                let Ok(copy) = stream.try_clone() else {
                    return PostAction::Remove;
                };
                state.open_desk(&name, size, scale, Some(copy));
                continue;
            }
            Ok(Request::InDesk { name, ask }) if state.may_open_desks() => {
                let Ok(copy) = stream.try_clone() else {
                    return PostAction::Remove;
                };
                state.in_desk(&name, *ask, Some(copy));
                continue;
            }
            // Answered by the user, whenever that is.
            Ok(Request::NeedUser { text }) if state.hidden.is_some() => {
                let Ok(copy) = stream.try_clone() else {
                    return PostAction::Remove;
                };
                state.need_user(text, copy);
                continue;
            }
            Ok(request) => state.answer(request),
            Err(error) => Reply::failed(format!("not understood: {error}")),
        };
        if send(stream, &reply).is_err() {
            return PostAction::Remove;
        }
    }
    if pending.len() > MAX_LINE {
        let _ = send(stream, &Reply::failed("request too long"));
        return PostAction::Remove;
    }
    PostAction::Continue
}

/// A client too slow to read its replies is dropped, never waited for.
pub fn send(stream: &mut &UnixStream, reply: &impl serde::Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(reply)?;
    line.push(b'\n');
    stream.write_all(&line)
}

impl Knead {
    fn may_open_desks(&self) -> bool {
        !self.locked() && !self.login
    }

    fn answer(&mut self, request: Request) -> Reply {
        if self.locked() && !matches!(request, Request::Stats | Request::Screens { .. }) {
            return Reply::failed("the screen is locked");
        }
        if let Some(why) = self.why_paused()
            && !matches!(request, Request::Stats)
        {
            return Reply::failed(why);
        }
        // The user it runs as may do all of this, but nobody has logged in yet.
        if self.login && !matches!(request, Request::State | Request::Stats | Request::Monitors) {
            return Reply::failed("nobody has logged in");
        }
        self.carry_out(request)
    }

    pub fn carry_out(&mut self, request: Request) -> Reply {
        match request {
            Request::State => Reply::done(Some(self.describe())),
            Request::Monitors => Reply::done(Some(self.describe_monitors())),
            Request::UseMonitors { monitors } => match self.override_monitors(monitors) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::Screens { on } if self.power_screens(on) => Reply::done(None),
            Request::Screens { .. } => Reply::failed("this Knead runs in a window"),
            Request::Stats => Reply::done(serde_json::to_value(self.take_stats()).ok()),
            Request::Pointer => Reply::done(Some(json!({
                "x": self.pointer_at.x,
                "y": self.pointer_at.y,
                "screen": self.output.name(),
                "rect": self.place,
            }))),
            Request::Reload => match self.reload() {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::Subscribe => Reply::done(None),
            Request::OpenDesk { .. } | Request::InDesk { .. } | Request::NeedUser { .. } => {
                Reply::failed("that cannot be asked here")
            }
            Request::HoldDesk { name, hold } => match self.hold_desk(&name, hold) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::VisitDesk { name } => match self.visit_desk(&name) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::LeaveDesk => {
                self.leave_desk();
                Reply::done(None)
            }
            Request::AnswerDesk { name, yes } => match self.answer_desk(&name, yes) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::CloseDesk { name } => match self.close_desk(&name) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::Desks => Reply::done(Some(self.describe_desks())),
            Request::Point { .. }
            | Request::Click { .. }
            | Request::Drag { .. }
            | Request::Scroll { .. }
            | Request::Type { .. }
            | Request::Press { .. }
            | Request::Glance { .. }
            | Request::Shot { .. } => self.use_hands(request),
            Request::Token => Reply::done(Some(self.new_token().into())),
            Request::Settings => Reply::done(Some(self.world.look.told())),
            Request::Themes => Reply::done(Some(self.describe_themes())),
            Request::ThemeValues { theme, tone } => {
                let tone = tone.map(Value::from);
                match self.look_with(theme.as_deref(), tone.as_ref()) {
                    Ok(look) => Reply::done(Some(look.told())),
                    Err(why) => Reply::failed(why),
                }
            }
            Request::Set { values } => match self.set_look(&values) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::Typing { on } => {
                self.panel_types(on);
                Reply::done(None)
            }
            Request::ShelfSpot { x, y } => {
                self.world.set_shelf_spot(knead_core::Point { x, y });
                self.changed();
                Reply::done(None)
            }
            Request::Preview {
                workspace,
                x,
                y,
                w,
                h,
            } => {
                self.preview_of = Some((workspace, Rect::new(x, y, w, h)));
                self.queue_redraw();
                Reply::done(None)
            }
            Request::Picture { window, most, file } => {
                match self.picture_of(WindowId(window), most, &file) {
                    Ok((w, h)) => Reply::done(Some(json!({ "w": w, "h": h }))),
                    Err(why) => Reply::failed(why),
                }
            }
            Request::Bind { bind } => match config::parse_bind(&bind, &config::default_mods()) {
                Ok(bind) => {
                    self.bind(bind);
                    Reply::done(None)
                }
                Err(why) => Reply::failed(why),
            },
            Request::Unbind { bind } => match config::parse_keys(&bind, &config::default_mods()) {
                Ok((mods, trigger)) => {
                    self.unbind(mods, &trigger);
                    Reply::done(None)
                }
                Err(why) => Reply::failed(why),
            },
            Request::Binds => Reply::done(Some(self.describe_binds())),
            Request::SaveScene => match self.save_scene() {
                Ok(scene) => Reply::done(serde_json::to_value(scene).ok()),
                Err(why) => Reply::failed(why),
            },
            Request::RestoreScene { scene } => match self.restore_scene(scene) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
            Request::Do(action) => match self.act(&action) {
                Ok(()) => Reply::done(None),
                Err(why) => Reply::failed(why),
            },
        }
    }

    /// Tell every subscriber. One that is too slow to keep up is dropped.
    pub fn broadcast(&mut self, event: &str, data: &Value) {
        let event = Event {
            event: event.to_owned(),
            data: data.clone(),
        };
        self.subscribers.retain(|stream| {
            let kept = send(&mut &*stream, &event).is_ok();
            if !kept {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            kept
        });
    }

    /// Tell subscribers about the layout, if it is not what they last heard.
    pub fn tell_subscribers(&mut self) {
        if self.subscribers.is_empty() {
            return;
        }
        let now = self.describe();
        if now != self.last_told {
            self.broadcast("state", &now);
            self.last_told = now;
        }
    }

    fn describe_binds(&self) -> Value {
        let binds = self.binds.iter().filter(|b| !b.label.is_empty());
        let binds = binds.map(|b| {
            let m = b.mods;
            let mods = [
                (m.logo, "Super"),
                (m.ctrl, "Ctrl"),
                (m.alt, "Alt"),
                (m.shift, "Shift"),
            ];
            let mut keys: Vec<String> = mods
                .into_iter()
                .filter(|(on, _)| *on)
                .map(|(_, name)| name.to_owned())
                .collect();
            keys.push(match &b.trigger {
                Trigger::Key(name) => name.clone(),
                Trigger::Button(272) => "Left drag".into(),
                Trigger::Button(273) => "Right drag".into(),
                Trigger::Button(n) => format!("Button {n}"),
                Trigger::WheelUp => "Scroll up".into(),
                Trigger::WheelDown => "Scroll down".into(),
            });
            json!({ "keys": keys, "label": b.label, "category": b.category })
        });
        binds.collect()
    }

    pub fn describe(&self) -> Value {
        let titles: serde_json::Map<String, Value> = self
            .windows
            .keys()
            .map(|id| {
                let (app, title) = self.names(*id);
                (
                    id.0.to_string(),
                    json!({ "app": app, "title": title, "pid": self.process_of(*id) }),
                )
            })
            .collect();
        let screen =
            |output: &Output, world: &World, layers: &Layers, place: &Rect, active: bool| {
                json!({ "name": output.name(), "active": active, "rect": place,
                "scale": output.current_scale().fractional_scale(),
                "workspaces": world.state(), "shelf": world.shelf(),
                "layers": Self::describe_layers(layers) })
            };
        let others = self.others.iter();
        let others = others.map(|m| screen(&m.output, &m.world, &m.layers, &m.place, false));
        let screens = [screen(
            &self.output,
            &self.world,
            &self.layers,
            &self.place,
            true,
        )];
        let mut screens: Vec<Value> = screens.into_iter().chain(others).collect();
        // Always in the same order, whichever is the current one.
        screens.sort_by_key(|s| s["name"].as_str().unwrap_or_default().to_owned());
        json!({ "screens": screens, "workspaces": self.world.state(), "windows": titles, "config_error": self.scripts.error,
            "sharing": self.sharing.active(), "turns": self.can_turn(), "keyboard": self.keys_shown(), "layers": self.layer_names(),
            "desks": self.list_desks(), "shelf": self.world.shelf(), "overview": self.world.overview(),
            "pips": self.world.pips().iter().map(|(id, _)| id).collect::<Vec<_>>() })
    }
}
