//! What the user keeps doing by hand after the same event, so that it can be
//! offered as an automation. Kept in one small file on this computer.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::find::home;

/// How soon after an event something counts as an answer to it.
const SOON: Duration = Duration::from_secs(20);
const ENOUGH: u32 = 2;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    off: bool,
    counts: BTreeMap<String, u32>,
    never: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub struct Habits {
    kept: Kept,
    /// The last event, and what has been counted for it.
    last: Option<(String, Instant, Vec<String>)>,
}

fn file() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map_or_else(|| home().join(".local/state"), PathBuf::from)
        .join("bread-shell/habits.json")
}

fn key(on: &str, deed: &str) -> String {
    format!("{on}|{deed}")
}

impl Habits {
    pub fn load() -> Self {
        let text = fs::read(file()).unwrap_or_default();
        Self {
            kept: serde_json::from_slice(&text).unwrap_or_default(),
            last: None,
        }
    }

    fn save(&self) {
        let save = || -> std::io::Result<()> {
            let path = file();
            fs::create_dir_all(path.parent().unwrap_or(&path))?;
            fs::write(path, serde_json::to_vec(&self.kept)?)
        };
        if let Err(error) = save() {
            tracing::warn!("habits.json: {error}");
        }
    }

    pub fn on(&self) -> bool {
        !self.kept.off
    }

    /// Turning it off also forgets what was counted.
    pub fn flip(&mut self) {
        self.kept.off = !self.kept.off;
        self.kept.counts.clear();
        self.last = None;
        self.save();
    }

    pub fn happened(&mut self, on: &str) {
        if self.on() {
            self.last = Some((on.to_owned(), Instant::now(), Vec::new()));
        }
    }

    /// The user did something. Returns the event to offer it for.
    pub fn did(&mut self, deed: &str) -> Option<String> {
        let (on, at, counted) = self.last.as_mut()?;
        let key = key(on, deed);
        if at.elapsed() > SOON || self.kept.never.contains(&key) || counted.contains(&key) {
            return None;
        }
        counted.push(key.clone());
        let on = on.clone();
        let count = self.kept.counts.entry(key.clone()).or_default();
        *count += 1;
        let enough = *count >= ENOUGH;
        if enough {
            self.kept.counts.remove(&key);
        }
        self.save();
        enough.then_some(on)
    }

    pub fn never(&mut self, on: &str, deed: &str) {
        self.kept.never.insert(key(on, deed));
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_something_repeated_is_offered() {
        // Saving fails quietly where there is no such folder.
        let mut h = Habits::default();
        assert_eq!(h.did("mute"), None, "nothing happened first");
        h.happened("dock");
        assert_eq!(h.did("mute"), None);
        assert_eq!(h.did("mute"), None, "once for each time it happens");
        h.happened("charger");
        assert_eq!(h.did("mute"), None, "a different event");
        h.happened("dock");
        assert_eq!(h.did("mute"), Some("dock".into()));
        h.kept.never.insert(key("dock", "mute"));
        for _ in 0..3 {
            h.happened("dock");
            assert_eq!(h.did("mute"), None);
        }
    }
}
