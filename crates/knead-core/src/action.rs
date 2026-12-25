//! Everything a key or a socket message can ask for. The JSON is the same as
//! an entry in BOS's `binds.json`, so one format works in both places.

use serde::{Deserialize, Serialize};

use crate::world::WindowId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// `3`, or `"e+1"` and `"e-1"` for the next and previous workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawWorkspace", into = "RawWorkspace")]
pub enum WorkspaceRef {
    Number(u32),
    Relative(i32),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RawWorkspace {
    Number(u32),
    Text(String),
}

impl TryFrom<RawWorkspace> for WorkspaceRef {
    type Error = String;

    fn try_from(raw: RawWorkspace) -> Result<Self, String> {
        match raw {
            RawWorkspace::Number(0) => Err("workspaces are numbered from 1".into()),
            RawWorkspace::Number(n) => Ok(Self::Number(n)),
            RawWorkspace::Text(text) => text
                .strip_prefix('e')
                .and_then(|n| n.parse().ok())
                .map(Self::Relative)
                .ok_or_else(|| format!("unknown workspace \"{text}\"")),
        }
    }
}

impl From<WorkspaceRef> for RawWorkspace {
    fn from(value: WorkspaceRef) -> Self {
        match value {
            WorkspaceRef::Number(n) => Self::Number(n),
            WorkspaceRef::Relative(n) => Self::Text(format!("e{n:+}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Exec {
        command: String,
    },
    Close,
    Exit,
    Float,
    Fullscreen,
    Pseudo,
    Layout {
        layout: String,
    },
    Focus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<Direction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<WorkspaceRef>,
    },
    FocusLast,
    Move {
        workspace: WorkspaceRef,
    },
    MoveDir {
        direction: Direction,
    },
    ResizeDir {
        #[serde(default)]
        x: f64,
        #[serde(default)]
        y: f64,
    },
    /// Lock the screen.
    Lock,
    /// Show every workspace at once, or go back.
    Overview,
    /// Put the focused window away in the bar, or bring the last one back.
    Tuck,
    /// Shrink the focused window to a corner, or bring it back.
    Pip,
    /// Stack the focused window with its neighbour, or take it out again.
    Stack,
    StackNext {
        #[serde(default)]
        back: bool,
    },
    /// Bring a window to the front, wherever it is.
    Show {
        window: WindowId,
    },
    /// Open a scene kept by the shell, by name.
    Scene {
        open: String,
    },
    /// Open a part of the panel, such as `find` or `control`.
    Panel {
        open: String,
    },
    /// Mouse only: move the window under the pointer.
    Drag,
    /// Mouse only: resize the window under the pointer.
    Resize,
    /// Run a function from the user's Lua. Only Lua itself can make one.
    #[serde(skip)]
    Call(u64),
}
