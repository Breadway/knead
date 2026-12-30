//! A recording in progress, and the workspace preview under the bar.

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use calloop::RegistrationToken;
use chrono::Local;
use serde_json::{Value, json};

use super::{HostOf, Shell, Tick, clock, item, list, paper, short};
use crate::{
    Item, Message,
    find::home,
    notices::Notice,
    web::{self, Download},
};

/// How long to rest on a workspace's number before it shows.
const PEEK_AFTER: Duration = Duration::from_millis(400);

pub struct Recording {
    child: Child,
    since: Instant,
    file: PathBuf,
}

#[derive(Default)]
pub struct Peek {
    space: usize,
    waiting: Option<RegistrationToken>,
}

fn start() -> Result<Recording> {
    let dir = home().join("Videos/Recordings");
    fs::create_dir_all(&dir)?;
    let name = Local::now().format("Recording_%Y-%m-%d_%H-%M-%S.mp4");
    let file = dir.join(name.to_string());
    let child = Command::new(std::env::current_exe()?)
        .arg("record")
        .arg(&file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("the recorder did not start")?;
    Ok(Recording {
        child,
        since: Instant::now(),
        file,
    })
}

impl Shell {
    pub(super) fn record(&mut self, host: &mut HostOf) {
        if self.recording.is_some() {
            return self.stop_recording(host);
        }
        self.close(host);
        match start() {
            Ok(recording) => self.recording = Some(recording),
            Err(error) => return self.tell_recording(host, "Could not record", &error.to_string()),
        }
        self.tick(host);
    }

    fn tell_recording(&mut self, host: &mut HostOf, title: &str, body: &str) {
        self.say(
            host,
            Notice {
                app: "Recording".into(),
                title: title.into(),
                body: body.into(),
                ..Notice::default()
            },
        );
    }

    pub(super) fn stop_recording(&mut self, host: &mut HostOf) {
        let Some(mut recording) = self.recording.take() else {
            return;
        };
        if self.view == "live" && self.live == "rec" {
            self.close(host);
        }
        self.show_live();
        // Closing its input is what tells it to finish.
        drop(recording.child.stdin.take());
        self.to.job(move || {
            let ended = recording.child.wait();
            let good = ended.is_ok_and(|s| s.success())
                && fs::metadata(&recording.file).is_ok_and(|m| m.len() > 0);
            Message::Recorded(good.then_some(recording.file))
        });
    }

    pub(super) fn recorded(&mut self, host: &mut HostOf, file: Option<PathBuf>) {
        match file {
            Some(_) => self.tell_recording(host, "Recording saved", "Videos/Recordings"),
            None => self.tell_recording(host, "The recording failed", "Is ffmpeg installed?"),
        }
    }

    /// It ends by itself if the screen is locked.
    pub(super) fn check_recording(&mut self, host: &mut HostOf) {
        let ended = |r: &mut Recording| r.child.try_wait().is_ok_and(|s| s.is_some());
        if self.recording.as_mut().is_some_and(ended) {
            self.stop_recording(host);
        }
    }

    pub(super) fn recording_item(&self) -> Option<Item> {
        let recording = self.recording.as_ref()?;
        Some(item(
            "rec",
            "cam",
            &clock(recording.since.elapsed().as_secs()),
        ))
    }

    /// breadweb is listened to for as long as it has a window.
    pub(super) fn find_browser(&mut self) {
        let windows = self.state["windows"].as_object().into_iter().flatten();
        let mut ours: Vec<u64> = windows
            .filter(|(_, w)| w["app"] == "breadweb")
            .filter_map(|(id, _)| id.parse().ok())
            .collect();
        ours.sort_unstable();
        if self.browser.is_some_and(|id| ours.contains(&id)) {
            return;
        }
        self.browser = ours.first().copied();
        if self.browser.is_some() {
            crate::web::follow(self.to.clone());
        }
    }

    pub(super) fn downloading(&mut self, host: &mut HostOf, all: Vec<Download>) {
        let shown = self.downloads_item();
        self.downloads = all;
        if self.downloads_item() != shown {
            self.show_live();
        }
        if self.view == "live" && self.live == "web" {
            if self.downloads.is_empty() {
                self.close(host);
            } else {
                self.refresh(host);
            }
        }
    }

    pub(super) fn downloads_item(&self) -> Option<Item> {
        let first = self.downloads.first()?;
        let far = match web::part(&self.downloads) {
            Some(part) => format!("{:.0}%", (part * 100.0).floor()),
            None if self.downloads.len() == 1 => first.note.clone(),
            None => self.downloads.len().to_string(),
        };
        let paused = self.downloads.iter().all(|d| d.paused);
        Some(item("web", if paused { "pause" } else { "down" }, &far))
    }

    pub(super) fn fill_downloads(&self) {
        let Some(first) = self.downloads.first() else {
            return;
        };
        let part = web::part(&self.downloads);
        let what = match self.downloads.len() {
            1 => format!("{}, {}", short(&first.name, 24), first.note),
            n => format!("{n} downloads"),
        };
        self.panel.set_live_what(what.into());
        let big = part.map_or_else(
            || "Downloading".to_owned(),
            |p| format!("{:.0}%", (p * 100.0).floor()),
        );
        self.panel.set_live_big(big.into());
        self.panel.set_live_part(part.unwrap_or(1.0));
        let paused = self.downloads.iter().all(|d| d.paused);
        let pause = if paused {
            item("web-pause:off", "", "Resume")
        } else {
            item("web-pause:on", "", "Pause")
        };
        let show = self.browser.map(|id| Item {
            on: true,
            ..item(format!("show:{id}"), "", "Show breadweb")
        });
        self.panel
            .set_live_buttons(list(show.into_iter().chain([pause]).collect()));
    }

    /// Shown for as long as an app is watching the screen or a window.
    pub(super) fn sharing_item(&self) -> Option<Item> {
        (self.state["sharing"] == true).then(|| item("share", "screen", "Sharing"))
    }

    pub(super) fn fill_sharing(&self) {
        self.panel
            .set_live_what("An app can see your screen or a window".into());
        self.panel.set_live_big("Sharing".into());
        self.panel.set_live_part(1.0);
        self.panel.set_live_buttons(list(Vec::new()));
    }

    pub(super) fn fill_recording(&self) {
        let Some(recording) = &self.recording else {
            return;
        };
        self.panel.set_live_what("Recording the screen".into());
        self.panel
            .set_live_big(clock(recording.since.elapsed().as_secs()).into());
        self.panel.set_live_part(1.0);
        self.panel.set_live_buttons(list(vec![Item {
            on: true,
            ..item("record", "", "Stop and save")
        }]));
    }

    // Workspace preview

    /// The mouse is on a workspace's number, or `None` when it has left.
    pub(super) fn point_at(&mut self, host: &mut HostOf, space: Option<usize>) {
        host.cancel(self.peek.waiting.take());
        let Some(space) = space else {
            if self.view == "peek" {
                self.close(host);
            }
            return;
        };
        self.peek.space = space;
        if self.view == "peek" {
            self.show_peek(host);
        } else if self.view.is_empty() {
            self.peek.waiting = host.later(PEEK_AFTER, Message::Tick(Tick::Peek));
        }
    }

    fn peeked(&self) -> Option<&Value> {
        let mut all = self.state["workspaces"].as_array()?.iter();
        all.find(|s| s["number"] == self.peek.space)
    }

    pub(super) fn show_peek(&mut self, host: &mut HostOf) {
        let there = self.peeked().is_some_and(|s| s["active"] != true);
        if !there {
            if self.view == "peek" {
                self.close(host);
            }
            return;
        }
        let place = super::shown_spaces(&self.state)
            .position(|s| s["number"] == self.peek.space)
            .unwrap_or(0);
        let x = 42.0 + 32.0 * place as f32;
        if self.view == "peek" {
            self.anchor = x;
            self.refresh(host);
        } else {
            self.open(host, "peek", Some(x));
        }
    }

    pub(super) fn fill_peek(&mut self, screen: (f32, f32)) {
        let windows = self.peeked().and_then(|s| s["windows"].as_array());
        let windows = windows.cloned().unwrap_or_default();
        let count = match windows.len() {
            0 => "No windows".to_owned(),
            1 => "1 window".to_owned(),
            n => format!("{n} windows"),
        };
        self.panel.set_peek_note(count.into());
        let shape = screen.1 / screen.0;
        self.panel.set_peek_shape(shape);
        self.panel
            .set_peek_title(format!("Workspace {}", self.peek.space).into());
        // Knead draws the windows themselves, on the empty part of the panel.
        let ask = json!({
            "request": "preview", "workspace": self.peek.space,
            "x": 16, "y": 44, "w": 248, "h": 248.0 * shape,
        });
        if let Err(error) = crate::knead::ask(&ask) {
            tracing::warn!("preview: {error}");
        }
    }

    // The bar

    pub(super) fn keep_turning(&mut self) {
        let turn = self.look["turn_screen"] != true;
        if let Err(error) = paper::keep("turn_screen", json!(turn)) {
            tracing::warn!("look.json: {error}");
        }
    }

    pub(super) fn hide_bar(&mut self) {
        let hide = self.look["bar_autohide"] != true;
        if let Err(error) = paper::keep("bar_autohide", json!(hide)) {
            tracing::warn!("look.json: {error}");
        }
    }
}
