//! Saved scenes, kept beside the user's Lua.

use std::{fs, path::PathBuf};

use anyhow::Result;
use knead_core::{
    Rect,
    layout::{Layout, Shape},
    tree::Axis,
};
use knead_ipc::Scene;

use crate::find::home;

/// Where Knead keeps what is chosen in the shell.
pub fn folder() -> PathBuf {
    std::env::var_os("KNEAD_LUA_DIR").map_or_else(
        || {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home().join(".config"))
                .join("knead")
        },
        PathBuf::from,
    )
}

fn file() -> PathBuf {
    folder().join("scenes.json")
}

pub fn load() -> Vec<Scene> {
    let Ok(text) = fs::read(file()) else {
        return Vec::new();
    };
    serde_json::from_slice(&text).unwrap_or_else(|error| {
        tracing::warn!("scenes.json: {error}");
        Vec::new()
    })
}

pub fn store(scenes: &[Scene]) -> Result<()> {
    let path = file();
    // A file that cannot be read may still be worth something to its owner.
    if fs::read(&path).is_ok_and(|t| serde_json::from_slice::<Vec<Scene>>(&t).is_err()) {
        fs::rename(&path, path.with_extension("json.broken"))?;
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let new = path.with_extension("json.new");
    fs::write(&new, serde_json::to_vec_pretty(scenes)?)?;
    fs::rename(new, path)?;
    Ok(())
}

/// Slots and their places, as fractions of the screen.
pub fn tiles(layout: &Layout) -> Vec<(usize, Rect)> {
    fn walk(shape: &Shape, r: Rect, out: &mut Vec<(usize, Rect)>) {
        match shape {
            Shape::Tile { front, .. } => out.push((*front, r)),
            Shape::Split { axis, ratio, a, b } => {
                let ratio = ratio.clamp(0.0, 1.0);
                let (first, second) = match axis {
                    Axis::Row => (
                        Rect::new(r.x, r.y, r.w * ratio, r.h),
                        Rect::new(r.x + r.w * ratio, r.y, r.w * (1.0 - ratio), r.h),
                    ),
                    Axis::Column => (
                        Rect::new(r.x, r.y, r.w, r.h * ratio),
                        Rect::new(r.x, r.y + r.h * ratio, r.w, r.h * (1.0 - ratio)),
                    ),
                };
                walk(a, first, out);
                walk(b, second, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(shape) = &layout.tiles {
        walk(shape, Rect::new(0.0, 0.0, 1.0, 1.0), &mut out);
    }
    for (slot, _) in &layout.floating {
        out.push((*slot, Rect::new(0.25, 0.2, 0.5, 0.6)));
    }
    out
}

/// What is printed on the key.
pub fn key_name(key: &str) -> String {
    match key.to_lowercase().as_str() {
        "bracketleft" => "[".into(),
        "bracketright" => "]".into(),
        "slash" => "/".into(),
        "comma" => ",".into(),
        "period" => ".".into(),
        "minus" => "-".into(),
        "equal" => "=".into(),
        "escape" => "Esc".into(),
        "return" => "Enter".into(),
        name if name.len() == 1 => name.to_uppercase(),
        name => {
            let mut name = name.replace('_', " ");
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            name
        }
    }
}
