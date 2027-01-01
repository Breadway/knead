//! Messages on Knead's socket: one JSON object per line, and one reply to each.
//!
//! ```json
//! {"request":"do","action":"focus","workspace":2}
//! {"ok":true}
//! ```

use knead_core::{Action, layout::Layout};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Requests longer than this are refused.
pub const MAX_LINE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    /// Workspaces and windows.
    State,
    /// Every screen that is plugged in, in the words `monitors.json` uses.
    Monitors,
    /// Use other settings for some screens until the config is next loaded.
    /// Each is written as in `monitors.json`, and takes that screen's place.
    UseMonitors { monitors: Vec<Value> },
    /// Turn every screen off, or on again. Moving the mouse does that too.
    Screens { on: bool },
    /// Counters for checking that an idle desktop really is idle.
    Stats,
    /// Where the pointer is on the active screen, and which screen that is.
    Pointer,
    /// Keep the connection open and send an [`Event`] for each change.
    Subscribe,
    /// Every look and spring setting.
    Settings,
    /// The themes there are, and what is wrong with any of them.
    Themes,
    /// Every value as it would be with another theme, or another side of it,
    /// `light` or `dark`. The desktop stays as it is.
    ThemeValues {
        theme: Option<String>,
        tone: Option<String>,
    },
    /// Change settings until the config is next loaded. All or nothing.
    Set {
        values: serde_json::Map<String, Value>,
    },
    /// A field in the panel can be typed in, or no longer, so that the
    /// keyboard on the screen comes and goes.
    Typing { on: bool },
    /// Where in the bar windows go when they are put away.
    ShelfSpot { x: f64, y: f64 },
    /// Draw a workspace's windows inside the open panel, this far from its
    /// corner. It goes when the panel closes.
    Preview {
        workspace: usize,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    /// Write a picture of a window to a file, no side longer than `most`: rows
    /// from the top, four bytes for each pixel, blue first. Says its size.
    Picture {
        window: u64,
        most: u32,
        file: std::path::PathBuf,
    },
    /// A word that lets an app come to the front once, soon. For when the user
    /// chose it somewhere else, such as in a notification.
    Token,
    /// Every keybind, with what it does.
    Binds,
    /// Add a keybind, written as in `binds.json`, until the config is next
    /// loaded. It replaces any other for the same keys.
    Bind { bind: Value },
    /// Remove the keybind for these keys, until the config is next loaded.
    Unbind { bind: Value },
    /// How this workspace is arranged, as a [`Scene`] without a name.
    SaveScene,
    /// Open a scene's windows on an empty workspace, arranged as they were.
    RestoreScene { scene: Scene },
    /// Read the config again. Fails, and changes nothing, if it has a mistake.
    Reload,
    /// Carry out an action, written as it would be in `binds.json`.
    Do(Action),
    /// Make a desktop that no screen shows, for an agent or a script. The reply
    /// comes when it is ready, and says what programs need in their environment
    /// to open there. It has a control socket of its own.
    OpenDesk {
        name: String,
        #[serde(default)]
        size: Option<(u32, u32)>,
        #[serde(default)]
        scale: Option<f64>,
    },
    /// Close one of them, and everything in it.
    CloseDesk { name: String },
    /// The desktops there are, as [`Request::OpenDesk`] describes them.
    Desks,
    /// Stop whoever uses a desktop, or let them go on. The user still can.
    HoldDesk { name: String, hold: Option<Hold> },
    /// Do something in a desktop as the user, also while it is held.
    InDesk { name: String, ask: Box<Request> },
    /// Take the user into a desktop on the whole screen, with their own mouse and
    /// keyboard. Whoever uses it waits.
    VisitDesk { name: String },
    /// Back to the user's own desktop. Super and Escape do that too.
    LeaveDesk,
    /// The user's answer to [`Request::NeedUser`].
    AnswerDesk { name: String, yes: bool },
    /// Ask the user for something. The reply comes with the answer. Only for a
    /// desktop's own socket.
    NeedUser { text: String },
    /// Write a small picture of the desktop to a file as [`Request::Picture`]
    /// does, unless nothing was drawn since `turn`. Says its size, and the turn
    /// to ask with next.
    Glance {
        most: u32,
        file: std::path::PathBuf,
        #[serde(default)]
        turn: Option<u64>,
    },
    /// Move the pointer. This and the rest are only for a desktop's own socket,
    /// and places are pixels in the picture that [`Request::Shot`] makes.
    Point { x: f64, y: f64 },
    /// `button` is `left`, `right` or `middle`.
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        times: Option<u32>,
    },
    /// Hold the left button on the way from one place to another.
    Drag { from: (f64, f64), to: (f64, f64) },
    /// In steps of a mouse wheel.
    Scroll {
        x: f64,
        y: f64,
        #[serde(default)]
        down: i32,
        #[serde(default)]
        right: i32,
    },
    /// Type into the window that has the keyboard.
    Type { text: String },
    /// Press keys together, such as `ctrl+s`.
    Press { keys: String },
    /// Write a PNG of the desktop, or of one window. Says its size.
    Shot {
        file: std::path::PathBuf,
        #[serde(default)]
        window: Option<u64>,
        #[serde(default = "yes")]
        pointer: bool,
    },
}

/// Why nobody but the user can use a desktop for now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    Paused,
    /// The user is doing something there.
    Taken,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    pub fn done(data: Option<Value>) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(error.into()),
        }
    }
}

/// A workspace that can be brought back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    #[serde(default)]
    pub name: String,
    pub windows: Vec<SceneWindow>,
    pub layout: Layout,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SceneWindow {
    /// The app's id. The next window with it takes this place.
    pub app: String,
    #[serde(default)]
    pub title: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub folder: String,
}

/// Sent to subscribers, one per line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Frames sent to the display.
    pub frames: u64,
    /// Times a blur was made instead of reused.
    #[serde(default)]
    pub blurs: u64,
    /// Times the event loop woke for any reason.
    pub wakeups: u64,
    /// Average and worst time to make a frame since the last request. This is
    /// time that passed, so waiting for a processor counts too.
    pub cpu_ms_average: f64,
    pub cpu_ms_worst: f64,
    /// The same for the GPU, or nothing if it cannot be measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_ms_average: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_ms_worst: Option<f64>,
    /// The latest frames that took much too long, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slow: Vec<SlowFrame>,
}

/// Where the time of a slow frame went.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SlowFrame {
    /// Seconds since Knead started.
    pub at: f64,
    /// How long it took, and how much of that Knead was really working.
    pub ms: f64,
    pub cpu_ms: f64,
    /// Times it had to make room for another program.
    pub pushed_aside: i64,
    /// Times memory had to be read from the disk or swap.
    pub loads: i64,
    pub parts: Vec<(String, f64)>,
    /// Event-loop wakes by source since the previous frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wakes: Vec<(String, u64)>,
    /// Parts of the draw phase, in milliseconds, in first-seen order.
    /// `gpu` is GPU time; the rest are CPU wall time. See the README.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draw: Vec<(String, f64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_actions_match_binds_json() {
        let r: Request =
            serde_json::from_str(r#"{"request":"do","action":"focus","workspace":"e-1"}"#).unwrap();
        assert!(matches!(r, Request::Do(Action::Focus { .. })));
        assert!(serde_json::from_str::<Request>(r#"{"request":"do","action":"fly"}"#).is_err());
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"request":"state"}"#).unwrap(),
            Request::State
        );
    }
}
