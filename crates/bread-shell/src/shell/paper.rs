//! Choosing a wallpaper, and colours to go with it.

use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use slint::Image;

use super::{HostOf, Shell, item, renew};
use crate::{
    Item, Message, Wall,
    colours::{self, TONES, Tone},
    find::home,
};

/// Enough for a few screens of them.
const MOST: usize = 60;
const SMALL: (u32, u32) = (300, 168);

#[derive(Default)]
pub struct Papers {
    /// Shown while the picker is open, and dropped with it.
    shown: Vec<(PathBuf, Image)>,
    tone: Tone,
    day: bool,
    chosen: Option<PathBuf>,
    trouble: String,
}

fn file() -> PathBuf {
    crate::scenes::folder().join("look.json")
}

fn saved() -> Map<String, Value> {
    let text = fs::read(file()).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

/// Knead notices the file and changes everything at once.
fn save(all: &Map<String, Value>) -> Result<()> {
    let path = file();
    fs::create_dir_all(path.parent().context("no folder")?)?;
    let new = path.with_extension("json.new");
    fs::write(&new, serde_json::to_vec_pretty(all)?)?;
    Ok(fs::rename(new, path)?)
}

/// Keep one more setting, without touching the others.
pub(super) fn keep(name: &str, value: Value) -> Result<()> {
    let mut all = saved();
    all.insert(name.to_owned(), value);
    save(&all)
}

pub(super) fn is_picture(path: &Path) -> bool {
    let kind = path.extension().and_then(|e| e.to_str());
    kind.is_some_and(|k| ["jpg", "jpeg", "png", "webp"].contains(&k.to_lowercase().as_str()))
}

fn pictures() -> Vec<PathBuf> {
    let folders = vec![
        (home().join("Pictures/Wallpapers"), 0),
        (home().join("Pictures/Backgrounds"), 0),
        (PathBuf::from("/usr/share/backgrounds"), 0),
    ];
    pictures_in(folders)
}

fn pictures_in(mut folders: Vec<(PathBuf, usize)>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    // One folder can be a link to another.
    let mut seen = HashSet::new();
    while let Some((folder, depth)) = folders.pop() {
        if !fs::canonicalize(&folder).is_ok_and(|real| seen.insert(real)) {
            continue;
        }
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() && depth < 2 {
                folders.push((path, depth + 1));
            } else if is_picture(&path) {
                found.push(path);
            }
        }
    }
    // The user's own come first.
    found.sort_by_key(|p| {
        let name = p.file_name().map(|n| n.to_ascii_lowercase());
        (p.starts_with("/usr"), name)
    });
    found.truncate(MOST);
    found
}

/// Reading a big picture takes a while, so small copies are kept.
fn small(path: &Path) -> Option<image::RgbImage> {
    let mut hash = DefaultHasher::new();
    let changed = fs::metadata(path).and_then(|m| m.modified()).ok();
    (path, changed, SMALL).hash(&mut hash);
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map_or_else(|| home().join(".cache"), PathBuf::from)
        .join("bread-shell/wallpapers");
    let kept = cache.join(format!("{:016x}.jpg", hash.finish()));
    if let Ok(picture) = image::open(&kept) {
        return Some(picture.into_rgb8());
    }
    let filter = image::imageops::FilterType::Triangle;
    let made = image::open(path)
        .ok()?
        .resize_to_fill(SMALL.0, SMALL.1, filter)
        .into_rgb8();
    let _ = fs::create_dir_all(&cache);
    let _ = made.save(kept);
    Some(made)
}

impl Shell {
    pub(super) fn start_papers(&mut self) {
        let all = saved();
        self.papers.tone = Tone::named(all.get("tone").and_then(Value::as_str).unwrap_or(""));
        self.papers.day = all.get("day").and_then(Value::as_bool).unwrap_or(false);
        self.sunset();
        self.asked_to_recolour();
    }

    /// BOS Settings can change the wallpaper too, and leaves the colours to us.
    pub(super) fn asked_to_recolour(&mut self) {
        let all = saved();
        if all.get("recolour") == Some(&json!(true)) {
            let path = all.get("wallpaper").and_then(Value::as_str);
            self.recolour(path.map(PathBuf::from));
        }
    }

    /// Change tone if it follows the sun and the sun has moved.
    pub(super) fn sunset(&mut self) {
        if self.papers.tone == Tone::Sun && self.papers.tone.is_day() != self.papers.day {
            self.recolour(None);
        }
    }

    pub(super) fn open_papers(&mut self) {
        self.papers.trouble.clear();
        self.papers.shown.clear();
        let to = self.to.clone();
        std::thread::spawn(move || {
            for path in pictures() {
                if let Some(picture) = small(&path)
                    && to.send(Message::Paper(path, picture)).is_err()
                {
                    return;
                }
            }
        });
    }

    pub(super) fn close_papers(&mut self) {
        self.papers.shown = Vec::new();
        self.panel
            .set_walls(renew(self.panel.get_walls(), Vec::new()));
    }

    pub(super) fn paper(&mut self, host: &mut HostOf, path: PathBuf, picture: &image::RgbImage) {
        let new = self.papers.shown.iter().all(|(p, _)| *p != path);
        if self.view == "paper" && new {
            self.papers.shown.push((path, super::shot::shown(picture)));
            self.refresh(host);
        }
    }

    pub(super) fn fill_papers(&mut self) {
        let current = self.look["wallpaper"].as_str().unwrap_or("").to_owned();
        let walls = self.papers.shown.iter().map(|(path, picture)| {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            Wall {
                path: path.display().to_string().into(),
                name: name.replace(['_', '-'], " ").into(),
                picture: picture.clone(),
                on: *path == Path::new(&current),
            }
        });
        self.panel
            .set_walls(renew(self.panel.get_walls(), walls.collect()));
        let tones = TONES.map(|(tone, name)| Item {
            on: tone == self.papers.tone,
            ..item(format!("tone:{name}"), "", name)
        });
        self.panel
            .set_tones(renew(self.panel.get_tones(), tones.to_vec()));
        let trouble = match self.papers.trouble.as_str() {
            "" if self.papers.shown.is_empty() => "Looking in Pictures/Wallpapers and Backgrounds",
            other => other,
        };
        self.panel.set_wall_trouble(trouble.into());
    }

    pub(super) fn set_tone(&mut self, name: &str) {
        self.papers.tone = match name {
            // From search: the other one.
            "" if self.papers.day => Tone::Dark,
            "" => Tone::Light,
            name => Tone::named(name),
        };
        self.recolour(None);
    }

    /// Work out colours, for a new picture or the one that is up.
    pub(super) fn recolour(&mut self, path: Option<PathBuf>) {
        self.papers.day = self.papers.tone.is_day();
        let (tone, day) = (self.papers.tone, self.papers.day);
        let current = || {
            let path = self.look["wallpaper"].as_str().filter(|p| !p.is_empty());
            path.map(PathBuf::from)
        };
        // The one just clicked may still be on its way.
        let Some(path) = path.or(self.papers.chosen.clone()).or_else(current) else {
            // Both sides have colours without one too.
            let kept = keep("day", json!(day)).and_then(|()| keep("tone", json!(tone.name())));
            self.papers.trouble = match kept {
                Err(error) => error.to_string(),
                Ok(()) => String::new(),
            };
            return;
        };
        self.papers.chosen = Some(path.clone());
        self.to.job(move || {
            let work = || {
                let mut all = saved();
                all.extend(colours::from_picture(&path, day)?);
                all.remove("recolour");
                all.insert("wallpaper".into(), json!(path));
                all.insert("tone".into(), json!(tone.name()));
                all.insert("day".into(), json!(day));
                save(&all)
            };
            Message::Coloured(work().err().map(|e: anyhow::Error| e.to_string()))
        });
    }

    pub(super) fn coloured(&mut self, host: &mut HostOf, trouble: Option<String>) {
        self.papers.trouble = trouble.unwrap_or_default();
        if self.view == "paper" {
            self.refresh(host);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_folder_is_not_shown_twice() {
        let top = std::env::temp_dir().join(format!("knead-papers-{}", std::process::id()));
        let (real, link) = (top.join("Backgrounds"), top.join("Wallpapers"));
        fs::create_dir_all(real.join("more")).unwrap();
        fs::write(real.join("a.png"), "").unwrap();
        fs::write(real.join("more/b.jpg"), "").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let found = pictures_in(vec![(link, 0), (real, 0)]);
        fs::remove_dir_all(top).unwrap();
        let names: Vec<_> = found.iter().filter_map(|p| p.file_name()).collect();
        assert_eq!(names, ["a.png", "b.jpg"]);
    }
}
