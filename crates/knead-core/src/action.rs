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

/// `3`, `"e+1"` and `"e-1"` for the next and previous workspace, or a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawWorkspace", into = "RawWorkspace")]
pub enum WorkspaceRef {
    Number(u32),
    Relative(i32),
    Named(String),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RawWorkspace {
    Number(u32),
    Text(String),
}

fn relative(text: &str) -> Option<i32> {
    text.strip_prefix('e')?.parse().ok()
}

/// Refuses names that could also mean something else.
pub fn check_name(name: &str) -> Result<(), String> {
    let plain = name.trim() == name && !name.chars().any(char::is_control);
    if name.is_empty() || !plain || name.chars().count() > 32 {
        return Err("a workspace's name needs between 1 and 32 letters".into());
    }
    if name.parse::<i64>().is_ok() || relative(name).is_some() || name.starts_with("name:") {
        return Err(format!("\"{name}\" cannot be a workspace's name"));
    }
    Ok(())
}

impl TryFrom<RawWorkspace> for WorkspaceRef {
    type Error = String;

    fn try_from(raw: RawWorkspace) -> Result<Self, String> {
        match raw {
            RawWorkspace::Number(0) => Err("workspaces are numbered from 1".into()),
            RawWorkspace::Number(n) => Ok(Self::Number(n)),
            RawWorkspace::Text(text) => {
                let text = text.trim();
                if let Ok(n) = text.parse() {
                    return Self::try_from(RawWorkspace::Number(n));
                }
                if let Some(n) = relative(text) {
                    return Ok(Self::Relative(n));
                }
                // As Hyprland writes it.
                let name = text.strip_prefix("name:").unwrap_or(text);
                check_name(name)?;
                Ok(Self::Named(name.to_owned()))
            }
        }
    }
}

impl From<WorkspaceRef> for RawWorkspace {
    fn from(value: WorkspaceRef) -> Self {
        match value {
            WorkspaceRef::Number(n) => Self::Number(n),
            WorkspaceRef::Relative(n) => Self::Text(format!("e{n:+}")),
            WorkspaceRef::Named(name) => Self::Text(name),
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
    /// Name the workspace on show. It then stays while it is empty. Without a
    /// name it is like any other again.
    NameWorkspace {
        #[serde(default)]
        name: String,
    },
    /// Lock the screen.
    Lock,
    /// Show every workspace at once, or go back.
    Overview,
    /// Show the keyboard on the screen, or put it away.
    Keyboard,
    /// Put the focused window away in the bar, or bring the last one back.
    Tuck,
    /// Shrink the focused window to a corner, or bring it back.
    Pip,
    /// Keep the focused window on every workspace, above the rest, or let it
    /// go again.
    Pin,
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
