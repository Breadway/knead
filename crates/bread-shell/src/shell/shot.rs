//! Screenshots: choosing what to capture, drawing on it, copying the text in
//! it, and pinning it above the windows. The full screen editor, and the
//! memory it needs, exist only while it is open.

use std::{
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::Local;
use image::{DynamicImage, GrayImage, ImageFormat, Luma, RgbImage, imageops};
use serde_json::json;
use slint::{
    Color, ComponentHandle, Image, PhysicalSize, SharedPixelBuffer,
    platform::software_renderer::PremultipliedRgbaColor,
};

use super::{HostOf, Shell, Window, copy, item, list, short, wire};
use crate::{
    Act, Capture, Finished, Mark, Message, Pinned, Theme,
    find::home,
    host::{Place, component},
    notices::Notice,
};

const EDITOR: &str = "bread-shot";
const INKS: [u32; 4] = [0xffff_5d5d, 0xffff_d166, 0xff6e_e1c8, 0xffff_ffff];
const TOOLS: [(&str, &str, &str); 6] = [
    ("arrow", "arrow", "Arrow"),
    ("box", "box", "Box"),
    ("pen", "pen", "Pen"),
    ("mark", "mark", "Highlight"),
    ("text", "text", "Text"),
    ("hide", "hide", "Hide"),
];
/// Smaller than this is a slip of the hand.
const LEAST: f32 = 8.0;

type Point = (f32, f32);
/// Left, top, width and height.
type Area = (f32, f32, f32, f32);

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub at: Area,
}

struct Drawn {
    tool: &'static str,
    ink: Color,
    points: Vec<Point>,
    text: String,
}

struct Pin {
    id: u32,
    ui: Pinned,
    window: Window,
    path: PathBuf,
    size: (f32, f32),
    k: f32,
    at: Point,
    /// Where it was, and where on it the button went down.
    grip: (Point, Point),
}

#[derive(Default)]
pub struct Shots {
    ui: Option<(Capture, Window)>,
    picture: RgbImage,
    /// Its pixels for each unit of length on the screen.
    dense: f32,
    /// Copy only, without a file in Pictures.
    copy_only: bool,
    down: Option<Point>,
    dragged: bool,
    area: Area,
    tool: &'static str,
    ink: usize,
    marks: Vec<Drawn>,
    drawing: bool,
    typing: bool,
    lines: Vec<Line>,
    /// The newest capture, for "annotate the last screenshot".
    last: Option<PathBuf>,
    pins: Vec<Pin>,
    next: u32,
}

pub(super) fn shown(picture: &RgbImage) -> Image {
    let (w, h) = picture.dimensions();
    Image::from_rgb8(SharedPixelBuffer::clone_from_slice(picture.as_raw(), w, h))
}

/// The whole screen, as Knead shows it now.
fn grab() -> Result<RgbImage> {
    let out = Command::new("timeout")
        .args(["3", "grim", "-t", "ppm", "-"])
        .stderr(Stdio::null())
        .output()?;
    ensure!(out.status.success(), "grim could not read the screen");
    from_ppm(&out.stdout).context("grim sent something strange")
}

pub fn from_ppm(bytes: &[u8]) -> Option<RgbImage> {
    let mut rest = bytes.strip_prefix(b"P6")?;
    let mut numbers = [0u32; 3];
    for n in &mut numbers {
        while rest.first()?.is_ascii_whitespace() {
            rest = &rest[1..];
        }
        let end = rest.iter().position(|b| !b.is_ascii_digit())?;
        *n = std::str::from_utf8(&rest[..end]).ok()?.parse().ok()?;
        rest = &rest[end..];
    }
    let [w, h, most] = numbers;
    (most == 255)
        .then(|| RgbImage::from_raw(w, h, rest.get(1..)?.to_vec()))
        .flatten()
}

fn png(picture: &RgbImage) -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::new());
    picture.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

/// Saves and copies. Copies alone are kept in memory, for the buttons on the
/// notification.
fn keep(picture: &RgbImage, copy_only: bool) -> Result<PathBuf> {
    let bytes = png(picture)?;
    let path = if copy_only {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").context("no runtime directory")?;
        PathBuf::from(dir).join("bread-shot.png")
    } else {
        let dir = home().join("Pictures/Screenshots");
        fs::create_dir_all(&dir)?;
        let name = Local::now().format("Screenshot_%Y-%m-%d_%H-%M-%S");
        let mut path = dir.join(format!("{name}.png"));
        for n in 2.. {
            if !path.exists() {
                break;
            }
            path = dir.join(format!("{name}_{n}.png"));
        }
        path
    };
    fs::write(&path, &bytes)?;
    copy(Some("image/png"), &bytes);
    Ok(path)
}

/// Windows have different backgrounds, some coloured. Taking the commonest
/// shade nearby as white makes the letters on all of them stand out.
fn on_white(picture: &GrayImage) -> GrayImage {
    const BLOCK: u32 = 24;
    let (w, h) = picture.dimensions();
    let mut out = GrayImage::new(w, h);
    for (left, top) in (0..h)
        .step_by(BLOCK as usize)
        .flat_map(|y| (0..w).step_by(BLOCK as usize).map(move |x| (x, y)))
    {
        let block = || {
            let down = top..(top + BLOCK).min(h);
            down.flat_map(move |y| (left..(left + BLOCK).min(w)).map(move |x| (x, y)))
        };
        let mut counts = [0u32; 256];
        for (x, y) in block() {
            counts[usize::from(picture.get_pixel(x, y).0[0])] += 1;
        }
        let common = (0..=255u8).max_by_key(|v| counts[usize::from(*v)]);
        for (x, y) in block() {
            let away = picture.get_pixel(x, y).0[0].abs_diff(common.unwrap_or(0));
            let ink = (f32::from(away) * 1.8) as u8;
            out.put_pixel(x, y, Luma([255 - ink]));
        }
    }
    out
}

/// Finds the text in a picture, line by line.
fn read(picture: &RgbImage) -> Result<Vec<Line>> {
    // Tesseract expects dark letters on white, and bigger than on a screen.
    let grey = on_white(&DynamicImage::ImageRgb8(picture.clone()).into_luma8());
    let (w, h) = grey.dimensions();
    let grey = imageops::resize(&grey, w * 2, h * 2, imageops::FilterType::Triangle);
    let mut bytes = Cursor::new(Vec::new());
    grey.write_to(&mut bytes, ImageFormat::Png)?;
    let mut child = Command::new("timeout")
        .args(["30", "tesseract", "stdin", "stdout", "--dpi", "192"])
        .args(["--psm", "11", "tsv"])
        .env("OMP_THREAD_LIMIT", "2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("no input")?;
    let writer = std::thread::spawn(move || input.write_all(bytes.get_ref()));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    ensure!(
        out.status.success(),
        "tesseract is not installed, or failed"
    );
    Ok(lines_of(&String::from_utf8_lossy(&out.stdout), 2.0))
}

fn lines_of(table: &str, scale: f32) -> Vec<Line> {
    let mut lines: Vec<(String, Line)> = Vec::new();
    for row in table.lines().skip(1) {
        let cells: Vec<&str> = row.split('\t').collect();
        let [level, page, block, par, line, _, x, y, w, h, sure, text] = cells[..] else {
            continue;
        };
        let n = |s: &str| s.parse::<f32>().unwrap_or(0.0);
        if level != "5" || n(sure) < 30.0 || text.trim().is_empty() {
            continue;
        }
        let (x, y, w, h) = (n(x) / scale, n(y) / scale, n(w) / scale, n(h) / scale);
        let id = [page, block, par, line].join(".");
        match lines.last_mut().filter(|(last, _)| *last == id) {
            Some((_, l)) => {
                l.text.push(' ');
                l.text.push_str(text);
                let (left, top) = (l.at.0.min(x), l.at.1.min(y));
                let right = (l.at.0 + l.at.2).max(x + w);
                let bottom = (l.at.1 + l.at.3).max(y + h);
                l.at = (left, top, right - left, bottom - top);
            }
            None => lines.push((
                id,
                Line {
                    text: text.to_owned(),
                    at: (x, y, w, h),
                },
            )),
        }
    }
    lines.into_iter().map(|(_, l)| l).collect()
}

fn between(a: Point, b: Point) -> Area {
    let (x, y) = (a.0.min(b.0), a.1.min(b.1));
    (x, y, (a.0 - b.0).abs(), (a.1 - b.1).abs())
}

impl Drawn {
    fn size(&self) -> f32 {
        let first = self.points.first().copied().unwrap_or_default();
        let far = |p: &Point| (p.0 - first.0).abs() + (p.1 - first.1).abs();
        self.points.iter().map(far).fold(0.0, f32::max)
    }

    fn mark(&self, k: f32, typing: bool) -> Mark {
        let first = self.points.first().copied().unwrap_or_default();
        let last = self.points.last().copied().unwrap_or_default();
        let wide = (4.0 / k).max(3.0);
        let mut mark = Mark {
            kind: "path".into(),
            ink: self.ink,
            wide,
            ..Mark::default()
        };
        match self.tool {
            "box" | "hide" => {
                mark.kind = self.tool.into();
                (mark.x, mark.y, mark.w, mark.h) = between(first, last);
            }
            "text" => {
                mark.kind = "text".into();
                mark.h = 24.0 / k;
                (mark.x, mark.y) = (first.0, first.1 - mark.h * 0.6);
                let cursor = if typing { "|" } else { "" };
                mark.text = format!("{}{cursor}", self.text).into();
            }
            "arrow" => {
                let angle = (last.1 - first.1).atan2(last.0 - first.0);
                let head = 17.0 / k;
                let barb = |turn: f32| {
                    let a = angle + turn;
                    (last.0 - a.cos() * head, last.1 - a.sin() * head)
                };
                let (l, r) = (barb(0.5), barb(-0.5));
                mark.commands = format!(
                    "M{} {}L{} {}M{} {}L{} {}L{} {}",
                    first.0, first.1, last.0, last.1, l.0, l.1, last.0, last.1, r.0, r.1
                )
                .into();
            }
            tool => {
                let points: Vec<_> = self
                    .points
                    .iter()
                    .map(|p| format!("{} {}", p.0, p.1))
                    .collect();
                mark.commands = format!("M{}", points.join("L")).into();
                if tool == "mark" {
                    mark.wide = 20.0 / k;
                    mark.ink = self.ink.with_alpha(0.42);
                }
            }
        }
        mark
    }
}

impl Shell {
    /// `what` is `region`, `copy`, `window`, `screen`, or something to do
    /// with the last one: `annotate`, `text` or `pin`.
    pub(super) fn shoot(&mut self, host: &mut HostOf, what: &str) {
        if let Some(path) = self.shots.last.clone()
            && ["annotate", "text", "pin"].contains(&what)
        {
            self.close(host);
            return self.with_shot(host, what, &path);
        }
        if !["region", "copy", "window", "screen"].contains(&what) {
            return self.tell(host, "Take a screenshot first", "Press Super+Shift+S.");
        }
        if self.shots.ui.is_some() {
            return;
        }
        // The panel and any notification leave first, so they are not in it.
        let wait = if self.view.is_empty() && self.showing.is_none() {
            0
        } else {
            320
        };
        self.close(host);
        self.end_toast(host);
        let what = what.to_owned();
        self.to.job(move || {
            std::thread::sleep(Duration::from_millis(wait));
            Message::Frame(what, grab().map_err(|e| e.to_string()))
        });
    }

    fn tell(&mut self, host: &mut HostOf, title: &str, body: &str) {
        self.say(
            host,
            Notice {
                app: "Screenshot".into(),
                title: title.into(),
                body: body.into(),
                passing: true,
                ..Notice::default()
            },
        );
    }

    /// The screen was read.
    pub(super) fn frame(&mut self, host: &mut HostOf, what: &str, frame: Result<RgbImage, String>) {
        let picture = match frame {
            Ok(picture) => picture,
            Err(why) => return self.tell(host, "Could not take a screenshot", &why),
        };
        self.shots.dense = picture.width() as f32 / host.width.max(1) as f32;
        self.shots.picture = picture;
        self.shots.copy_only = what == "copy";
        let (w, h) = self.shots.picture.dimensions();
        let whole = (0.0, 0.0, w as f32, h as f32);
        let focused = self.places().into_iter().find(|(_, f)| *f).map(|(r, _)| r);
        self.shots.area = focused.unwrap_or(whole);
        match what {
            "screen" => {
                self.shots.area = whole;
                self.snap(host);
            }
            "window" => self.snap(host),
            _ => {
                (self.shots.down, self.shots.dragged) = (None, false);
                self.open_editor(host, "pick");
                self.show_area();
            }
        }
    }

    /// Windows on this workspace, front to back, and whether each has focus.
    fn places(&self) -> Vec<(Area, bool)> {
        let spaces = self.state["workspaces"].as_array();
        let here = spaces.and_then(|s| s.iter().find(|s| s["active"] == true));
        let windows = here.and_then(|s| s["windows"].as_array());
        let mut windows: Vec<_> = windows.into_iter().flatten().collect();
        windows.retain(|w| w["hidden"] != true);
        windows.reverse();
        windows.sort_by_key(|w| (w["fullscreen"] != true, w["floating"] != true));
        let (sw, sh) = self.shots.picture.dimensions();
        let place = |w: &&serde_json::Value| {
            let n = |name: &str| {
                let length = w["rect"][name].as_f64().unwrap_or(0.0) as f32;
                (length * self.shots.dense).round()
            };
            let (x, y) = (n("x").max(0.0), n("y").max(0.0));
            let right = (n("x") + n("w")).min(sw as f32);
            let bottom = (n("y") + n("h")).min(sh as f32);
            ((x, y, right - x, bottom - y), w["focused"] == true)
        };
        windows
            .iter()
            .map(place)
            .filter(|((_, _, w, h), _)| *w > 1.0 && *h > 1.0)
            .collect()
    }

    fn open_editor(&mut self, host: &mut HostOf, mode: &str) {
        self.close_editor(host);
        let made = component(Capture::new).and_then(|(ui, window)| {
            wire(&ui.global::<Act>(), &self.to);
            Self::paint(&ui.global::<Theme>(), super::dressed(&self.look, "capture"));
            ui.set_mode(mode.into());
            ui.set_picture(shown(&self.shots.picture));
            let size = (host.width.max(1) as u32, host.height.max(1) as u32);
            window.set_size(PhysicalSize::new(size.0, size.1));
            ui.show()?;
            host.open(EDITOR, &window, Place::Whole, size, true)?;
            Ok((ui, window))
        });
        match made {
            Ok(made) => self.shots.ui = Some(made),
            Err(error) => tracing::warn!("screenshot: {error}"),
        }
    }

    /// Returns false if there was none.
    pub(super) fn close_editor(&mut self, host: &mut HostOf) -> bool {
        host.close(EDITOR);
        // Slint keeps a window, and the picture in it, until it is hidden.
        let ui = self.shots.ui.take();
        ui.is_some_and(|(ui, _)| ui.hide().is_ok())
    }

    fn end_editor(&mut self, host: &mut HostOf) {
        self.close_editor(host);
        self.shots.picture = RgbImage::default();
        self.shots.marks = Vec::new();
        self.shots.lines = Vec::new();
        self.shots.typing = false;
    }

    /// Escape was pressed. Returns false if this is not about a screenshot.
    pub(super) fn leave_shot(&mut self, host: &mut HostOf) -> bool {
        if self.shots.ui.is_none() {
            return false;
        }
        if std::mem::take(&mut self.shots.typing) {
            self.shots.marks.pop();
            self.show_marks();
        } else {
            self.end_editor(host);
        }
        true
    }

    fn show_area(&self) {
        let Some((ui, _)) = &self.shots.ui else {
            return;
        };
        let (x, y, w, h) = self.shots.area;
        let n = self.shots.dense;
        ui.set_box_x(x / n);
        ui.set_box_y(y / n);
        ui.set_box_w(w / n);
        ui.set_box_h(h / n);
        ui.set_size_text(format!("{} × {}", w.round(), h.round()).into());
    }

    fn pick(&mut self, host: &mut HostOf, what: &str, at: Point) {
        let (w, h) = self.shots.picture.dimensions();
        let n = self.shots.dense;
        let at = (
            (at.0 * n).clamp(0.0, w as f32),
            (at.1 * n).clamp(0.0, h as f32),
        );
        match (what, self.shots.down) {
            ("pick-down", _) => self.shots.down = Some(at),
            ("pick-up", Some(_)) => {
                self.shots.down = None;
                let (_, _, w, h) = self.shots.area;
                if w >= LEAST && h >= LEAST {
                    return self.snap(host);
                }
                self.shots.dragged = false;
            }
            ("pick-move", Some(from)) => {
                let (_, _, w, h) = between(from, at);
                self.shots.dragged |= w.max(h) > 6.0;
                if self.shots.dragged {
                    self.shots.area = between(from, at);
                }
            }
            ("pick-move", None) => {
                let over = |(x, y, w, h): &Area| {
                    at.0 >= *x && at.0 <= x + w && at.1 >= *y && at.1 <= y + h
                };
                let mut places = self.places().into_iter().map(|(r, _)| r);
                let whole = (0.0, 0.0, w as f32, h as f32);
                self.shots.area = places.find(over).unwrap_or(whole);
            }
            _ => {}
        }
        self.show_area();
    }

    /// Take what is inside the box.
    fn snap(&mut self, host: &mut HostOf) {
        let (x, y, w, h) = self.shots.area;
        let whole = std::mem::take(&mut self.shots.picture);
        let n = |v: f32| v.round().max(0.0) as u32;
        let cut = imageops::crop_imm(&whole, n(x), n(y), n(w).max(1), n(h).max(1)).to_image();
        self.end_editor(host);
        self.store(cut, self.shots.copy_only, "Screenshot saved");
    }

    fn store(&self, picture: RgbImage, copy_only: bool, title: &str) {
        let title = if copy_only {
            "Copied to the clipboard"
        } else {
            title
        };
        let title = title.to_owned();
        self.to.job(move || {
            let size = picture.dimensions();
            let kept = keep(&picture, copy_only).map_err(|e| e.to_string());
            Message::Shot {
                title,
                size,
                kept,
                copy_only,
            }
        });
    }

    pub(super) fn stored(
        &mut self,
        host: &mut HostOf,
        title: String,
        (w, h): (u32, u32),
        kept: Result<PathBuf, String>,
        copy_only: bool,
    ) {
        let path = match kept {
            Ok(path) => path,
            Err(why) => return self.tell(host, "Could not save the screenshot", &why),
        };
        let place = if copy_only {
            format!("{w} × {h}")
        } else {
            "Pictures/Screenshots, and copied".to_owned()
        };
        let act =
            |verb: &str, label: &str| (format!("{verb}:{}", path.display()), label.to_owned());
        let actions = vec![
            act("annotate", "Annotate"),
            act("text", "Copy text"),
            act("pin", "Pin"),
        ];
        let file = (!copy_only).then(|| path.display().to_string());
        std::thread::spawn(move || {
            let data = json!({ "mode": "region", "clipboard": true, "path": file });
            crate::breadd::tell("shot", "bread.shot.captured", &data);
        });
        self.shots.last = Some(path);
        self.say(
            host,
            Notice {
                app: "Screenshot".into(),
                title,
                body: place,
                actions,
                sound: Some("shot"),
                ..Notice::default()
            },
        );
    }

    /// Annotate, read or pin a saved capture.
    pub(super) fn with_shot(&mut self, host: &mut HostOf, what: &str, path: &Path) {
        let picture = match image::open(path) {
            Ok(picture) => picture.into_rgb8(),
            Err(error) => {
                return self.tell(host, "That screenshot is gone", &error.to_string());
            }
        };
        if what == "pin" {
            return self.pin(host, &picture, path);
        }
        self.shots.last = Some(path.to_owned());
        self.shots.marks.clear();
        self.shots.lines.clear();
        (self.shots.drawing, self.shots.typing) = (false, false);
        self.shots.picture = picture;
        if self.shots.tool.is_empty() {
            self.shots.tool = "arrow";
        }
        self.open_editor(host, what);
        let (w, h) = self.shots.picture.dimensions();
        let k = self.scale(host);
        if let Some((ui, _)) = &self.shots.ui {
            ui.set_across(w as f32);
            ui.set_down(h as f32);
            ui.set_k(k);
            ui.set_inks(list(INKS.map(Color::from_argb_encoded).to_vec()));
        }
        self.show_tools();
        if what == "text" {
            self.say_in_editor("Looking for text");
            let (picture, path) = (self.shots.picture.clone(), path.to_owned());
            self.to
                .job(move || Message::Lines(path, read(&picture).map_err(|e| e.to_string())));
        }
    }

    fn scale(&self, host: &HostOf) -> f32 {
        let (w, h) = self.shots.picture.dimensions();
        let across = (host.width as f32 - 80.0) / w.max(1) as f32;
        let down = (host.height as f32 - 78.0 - 60.0) / h.max(1) as f32;
        across.min(down).clamp(0.05, 1.8)
    }

    fn say_in_editor(&self, text: &str) {
        if let Some((ui, _)) = &self.shots.ui {
            ui.set_say(text.into());
        }
    }

    fn show_tools(&self) {
        let Some((ui, _)) = &self.shots.ui else {
            return;
        };
        let mut tools = Vec::new();
        if ui.get_mode() == "annotate" {
            tools.extend(TOOLS.map(|(id, icon, title)| crate::Item {
                on: self.shots.tool == id,
                ..item(format!("shot-tool:{id}"), icon, title)
            }));
            tools.push(item("shot-undo", "undo", ""));
            tools.push(item("shot-pin", "pin", "Pin"));
            tools.push(item("shot-save", "check", "Save"));
        } else if !self.shots.lines.is_empty() {
            tools.push(item("shot-lines", "text", "Copy all"));
        }
        tools.push(item("shot-close", "x", ""));
        ui.set_tools(list(tools));
        ui.set_ink(self.shots.ink as i32);
    }

    fn marks(&self, k: f32) -> Vec<Mark> {
        let last = self.shots.marks.len().wrapping_sub(1);
        let mark = |(i, m): (usize, &Drawn)| m.mark(k, self.shots.typing && i == last);
        self.shots.marks.iter().enumerate().map(mark).collect()
    }

    fn show_marks(&self) {
        if let Some((ui, _)) = &self.shots.ui {
            ui.set_marks(list(self.marks(ui.get_k())));
        }
    }

    fn draw_ink(&mut self, what: &str, at: Point) {
        match what {
            "ink-down" => {
                self.end_typing();
                let tool = self.shots.tool;
                self.shots.marks.push(Drawn {
                    tool,
                    ink: Color::from_argb_encoded(INKS[self.shots.ink % INKS.len()]),
                    points: vec![at],
                    text: String::new(),
                });
                self.shots.typing = tool == "text";
                self.shots.drawing = tool != "text";
            }
            "ink-move" if self.shots.drawing => {
                if let Some(mark) = self.shots.marks.last_mut() {
                    if !["pen", "mark"].contains(&mark.tool) {
                        mark.points.truncate(1);
                    }
                    mark.points.push(at);
                }
            }
            "ink-up" if std::mem::take(&mut self.shots.drawing) => {
                self.shots
                    .marks
                    .retain(|m| m.tool == "text" || m.size() > 4.0);
            }
            _ => return,
        }
        self.show_marks();
    }

    fn end_typing(&mut self) {
        if std::mem::take(&mut self.shots.typing) {
            self.shots
                .marks
                .retain(|m| m.tool != "text" || !m.text.trim().is_empty());
        }
    }

    /// Something was typed in the editor.
    pub(super) fn shot_key(&mut self, host: &mut HostOf, ctrl: bool, text: &str) {
        let Some(mode) = self.shots.ui.as_ref().map(|(ui, _)| ui.get_mode()) else {
            return;
        };
        let enter = text == "\n" || text == "\r";
        if ctrl {
            if text == "z" {
                self.shot_act(host, "shot-undo", "");
            }
        } else if self.shots.typing && !enter {
            if let Some(mark) = self.shots.marks.last_mut() {
                if text == "\u{8}" {
                    mark.text.pop();
                } else {
                    // Arrows and the like are sent as private characters.
                    let plain =
                        |c: &char| !c.is_control() && !('\u{e000}'..='\u{f8ff}').contains(c);
                    mark.text.extend(text.chars().filter(plain));
                }
            }
            self.show_marks();
        } else if self.shots.typing {
            self.end_typing();
            self.show_marks();
        } else if enter {
            match mode.as_str() {
                "pick" => self.snap(host),
                "annotate" => self.shot_act(host, "shot-save", ""),
                _ => self.shot_act(host, "shot-lines", ""),
            }
        }
    }

    pub(super) fn shot_act(&mut self, host: &mut HostOf, verb: &str, rest: &str) {
        match verb {
            "shot-tool" => {
                self.end_typing();
                if let Some((id, ..)) = TOOLS.iter().find(|(id, ..)| *id == rest) {
                    self.shots.tool = id;
                }
                self.show_marks();
                self.show_tools();
            }
            "shot-ink" => {
                self.shots.ink = rest.parse().unwrap_or(0) % INKS.len();
                self.show_tools();
            }
            "shot-undo" => {
                self.shots.typing = false;
                self.shots.marks.pop();
                self.show_marks();
            }
            "shot-save" | "shot-pin" => {
                self.end_typing();
                let Some(done) = self.finish() else {
                    return self.end_editor(host);
                };
                self.end_editor(host);
                if verb == "shot-pin" {
                    match keep(&done, false) {
                        Ok(path) => self.pin(host, &done, &path),
                        Err(error) => tracing::warn!("screenshot: {error}"),
                    }
                } else {
                    self.store(done, false, "Saved and copied");
                }
            }
            "shot-lines" | "shot-line" => {
                let lines = &self.shots.lines;
                let text = match rest.parse::<usize>() {
                    Ok(i) => lines.get(i).map(|l| l.text.clone()),
                    Err(_) => {
                        let all: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
                        (!all.is_empty()).then(|| all.join("\n"))
                    }
                };
                self.end_editor(host);
                if let Some(text) = text {
                    copy(None, text.as_bytes());
                    self.tell(host, "Text copied", &short(&text, 70));
                }
            }
            _ => self.end_editor(host),
        }
    }

    /// The picture with everything drawn on it.
    fn finish(&self) -> Option<RgbImage> {
        let (ui, _) = self.shots.ui.as_ref()?;
        let (w, h) = self.shots.picture.dimensions();
        let (made, window) = component(Finished::new).ok()?;
        made.set_picture(ui.get_picture());
        made.set_across(w as f32);
        made.set_down(h as f32);
        made.set_marks(list(self.marks(ui.get_k())));
        window.set_size(PhysicalSize::new(w, h));
        made.show().ok()?;
        let mut pixels = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        let drawn = window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, w as usize);
        });
        let _ = made.hide();
        let bytes = pixels
            .iter()
            .flat_map(|p| [p.red, p.green, p.blue])
            .collect();
        RgbImage::from_raw(w, h, bytes).filter(|_| drawn)
    }

    pub(super) fn found_text(&mut self, path: &Path, lines: Result<Vec<Line>, String>) {
        let reading = self
            .shots
            .ui
            .as_ref()
            .is_some_and(|(ui, _)| ui.get_mode() == "text");
        if !reading || self.shots.last.as_deref() != Some(path) {
            return;
        }
        let say = match &lines {
            Ok(lines) if lines.is_empty() => "No text found in this capture".to_owned(),
            Ok(_) => "Click a line to copy it".to_owned(),
            Err(why) => why.clone(),
        };
        self.shots.lines = lines.unwrap_or_default();
        self.say_in_editor(&say);
        let marks = self.shots.lines.iter().map(|l| Mark {
            text: l.text.as_str().into(),
            x: l.at.0,
            y: l.at.1,
            w: l.at.2,
            h: l.at.3,
            ..Mark::default()
        });
        if let Some((ui, _)) = &self.shots.ui {
            ui.set_lines(list(marks.collect()));
        }
        self.show_tools();
    }

    // Pins

    fn pin(&mut self, host: &mut HostOf, picture: &RgbImage, path: &Path) {
        let (w, h) = picture.dimensions();
        let size = (w.max(1) as f32, h.max(1) as f32);
        let k = (380.0 / size.0)
            .min(300.0 / size.1)
            .min(1.0 / host.scale() as f32);
        let step = 26.0 * (self.shots.pins.len() % 8) as f32;
        let at = (
            host.width as f32 - size.0 * k - 40.0 - step,
            (host.height as f32 - size.1 * k - 40.0 - step).max(60.0),
        );
        self.shots.next += 1;
        let id = self.shots.next;
        let made = component(Pinned::new).and_then(|(ui, window)| {
            wire(&ui.global::<Act>(), &self.to);
            Self::paint(&ui.global::<Theme>(), super::dressed(&self.look, "capture"));
            ui.set_id(id.to_string().into());
            ui.set_picture(shown(picture));
            ui.show()?;
            let pin = Pin {
                id,
                ui,
                window,
                path: path.to_owned(),
                size,
                k,
                at,
                grip: (at, at),
            };
            let (place, size) = pin.place();
            host.open(pin.name(), &pin.window, place, size, false)?;
            Ok(pin)
        });
        match made {
            Ok(pin) => self.shots.pins.push(pin),
            Err(error) => tracing::warn!("pin: {error}"),
        }
    }

    /// The mouse did something on a screenshot or pin.
    pub(super) fn shot_at(&mut self, host: &mut HostOf, what: &str, x: f32, y: f32) {
        if what.starts_with("pick") {
            return self.pick(host, what, (x, y));
        }
        if what.starts_with("ink") {
            return self.draw_ink(what, (x, y));
        }
        let (verb, id) = what.split_once(':').unwrap_or((what, ""));
        let id = id.parse().unwrap_or(0);
        let Some(i) = self.shots.pins.iter().position(|p| p.id == id) else {
            return;
        };
        let pin = &mut self.shots.pins[i];
        match verb {
            "pin-down" => pin.grip = (pin.at, (x, y)),
            // Knead measures from where the pin was when the button went
            // down, until it is let go.
            "pin-move" => {
                let (from, grip) = pin.grip;
                pin.at = (from.0 + x - grip.0, from.1 + y - grip.1);
                let (w, h) = (pin.size.0 * pin.k, pin.size.1 * pin.k);
                pin.at.0 = pin.at.0.clamp(40.0 - w, host.width as f32 - 40.0);
                pin.at.1 = pin.at.1.clamp(40.0 - h, host.height as f32 - 40.0);
            }
            "pin-zoom" if y != 0.0 => {
                let k = (pin.k * if y > 0.0 { 1.08 } else { 0.926 }).clamp(0.12, 2.0);
                pin.at.0 += pin.size.0 * (pin.k - k) / 2.0;
                pin.at.1 += pin.size.1 * (pin.k - k) / 2.0;
                pin.k = k;
            }
            "pin-close" | "pin-edit" => {
                let pin = self.shots.pins.remove(i);
                host.close(&pin.name());
                let _ = pin.ui.hide();
                if verb == "pin-edit" {
                    self.with_shot(host, "annotate", &pin.path);
                }
                return;
            }
            _ => return,
        }
        let (place, size) = pin.place();
        host.arrange(&pin.name(), place, size);
    }

    pub(super) fn paint_shots(&self) {
        if let Some((ui, _)) = &self.shots.ui {
            Self::paint(&ui.global::<Theme>(), super::dressed(&self.look, "capture"));
        }
        for pin in &self.shots.pins {
            Self::paint(
                &pin.ui.global::<Theme>(),
                super::dressed(&self.look, "capture"),
            );
        }
    }
}

impl Pin {
    fn name(&self) -> String {
        format!("bread-pin-{}", self.id)
    }

    fn place(&self) -> (Place, (u32, u32)) {
        let side = |n: f32| (n * self.k).round().max(24.0) as u32;
        let at = Place::At(self.at.0.round() as i32, self.at.1.round() as i32);
        (at, (side(self.size.0), side(self.size.1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grims_pictures_are_read() {
        let mut bytes = b"P6\n2 1\n255\n".to_vec();
        bytes.extend([1, 2, 3, 10, 5, 6]);
        let picture = from_ppm(&bytes).unwrap();
        assert_eq!(picture.dimensions(), (2, 1));
        assert_eq!(picture.get_pixel(1, 0).0, [10, 5, 6]);
        assert!(from_ppm(&bytes[..12]).is_none(), "cut short");
        assert!(from_ppm(b"nonsense").is_none());
    }

    #[test]
    fn any_background_becomes_white() {
        let mut picture = GrayImage::from_pixel(60, 30, Luma([70]));
        picture.put_pixel(5, 5, Luma([230]));
        let out = on_white(&picture);
        assert_eq!(out.get_pixel(50, 20).0, [255]);
        assert_eq!(out.get_pixel(5, 5).0, [0]);
    }

    #[test]
    fn words_become_lines() {
        let table = "level\tpage\tblock\tpar\tline\tword\tleft\ttop\twidth\theight\tconf\ttext\n\
            5\t1\t1\t1\t1\t1\t10\t20\t40\t10\t96\tHello\n\
            5\t1\t1\t1\t1\t2\t60\t18\t40\t14\t91\tthere\n\
            5\t1\t1\t1\t2\t1\t10\t40\t40\t10\t5\tsmudge\n\
            5\t1\t2\t1\t1\t1\t10\t60\t40\t10\t80\tBye\n";
        let lines = lines_of(table, 2.0);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Hello there");
        assert_eq!(lines[0].at, (5.0, 9.0, 45.0, 7.0));
        assert_eq!(lines[1].text, "Bye");
    }
}
