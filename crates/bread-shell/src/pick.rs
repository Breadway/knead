//! Asks the user what to share, for the desktop portal, which runs this
//! program as `knead-share-picker`. The panel shows the choice, and this only
//! carries the question there and the answer back.
//!
//! The portal's settings are shared with Hyprland, so outside Knead, or if the
//! panel does not answer, Hyprland's own picker takes over.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use image::RgbImage;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::knead;

pub const NAME: &str = "knead-share-picker";
/// The panel is a moment away, or it is not there.
const PATIENCE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// What the portal calls it.
    pub id: u32,
    /// What Knead calls it.
    pub window: u64,
    pub app: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub screens: Vec<String>,
    pub windows: Vec<Window>,
}

/// Something to share, and how it looks now.
pub struct Card {
    pub answer: String,
    pub app: String,
    pub name: String,
    pub picture: Option<RgbImage>,
}

/// `4:eDP1:0:0:1920:1200;` for each screen, with the length of its name first.
fn screens(mut text: &str) -> Vec<String> {
    let mut found = Vec::new();
    while let Some((length, rest)) = text.split_once(':') {
        let length = length.parse().unwrap_or(usize::MAX);
        let Some(name) = rest.get(..length) else {
            break;
        };
        found.push(name.to_owned());
        text = rest[length..].split_once(';').map_or("", |(_, r)| r);
    }
    found
}

fn windows(text: &str) -> Vec<Window> {
    let one = |line: &str| {
        let (id, rest) = line.split_once("[HC>]")?;
        let (app, rest) = rest.split_once("[HT>]")?;
        let (title, window) = rest.split_once("[HE>]")?;
        Some(Window {
            id: id.parse().ok()?,
            window: window.parse().ok()?,
            app: app.to_owned(),
            title: title.to_owned(),
        })
    };
    text.split("[HA>]").filter_map(one).collect()
}

/// Waits for the panel, and then for as long as the user takes.
fn answer(offer: &Offer) -> Result<Option<String>> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("no runtime folder")?;
    let path = PathBuf::from(dir).join(format!("bread-share-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let reach = || -> Result<UnixStream> {
        let open = format!("share:{}", path.display());
        knead::ask(&json!({ "request": "do", "action": "panel", "open": open }))?;
        let begun = Instant::now();
        while begun.elapsed() < PATIENCE {
            if let Ok((stream, _)) = listener.accept() {
                return Ok(stream);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bail!("the panel did not answer")
    };
    let reached = reach();
    let _ = std::fs::remove_file(&path);
    let mut stream = reached?;
    stream.set_nonblocking(false)?;
    writeln!(stream, "{}", serde_json::to_string(offer)?)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    // Nothing means that the panel was closed.
    Ok(Some(line.trim().to_owned()).filter(|l| !l.is_empty()))
}

pub fn run(args: &[String]) -> Result<()> {
    let list = |name: &str| std::env::var(name).unwrap_or_default();
    let offer = Offer {
        screens: screens(&list("XDPH_OUTPUT_SHARING_LIST")),
        windows: windows(&list("XDPH_WINDOW_SHARING_LIST")),
    };
    let chosen = if std::env::var_os("KNEAD_SOCKET").is_some() {
        answer(&offer)
    } else {
        bail_out(args)
    };
    match chosen {
        Ok(Some(chosen)) => {
            let again = args.iter().any(|a| a == "--allow-token");
            println!("[SELECTION]{}/{chosen}", if again { "r" } else { "" });
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => {
            eprintln!("{NAME}: {error}");
            bail_out(args).map(|_| ())
        }
    }
}

/// Only returns if Hyprland's picker is not there either.
fn bail_out(args: &[String]) -> Result<Option<String>> {
    let error = Command::new("hyprland-share-picker").args(args).exec();
    Err(error).context("hyprland-share-picker")
}

fn is_built_in(screen: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|s| screen.starts_with(s))
}

fn screen_picture(name: &str) -> Option<RgbImage> {
    let out = Command::new("timeout")
        .args(["3", "grim", "-o", name, "-s", "0.35", "-t", "ppm", "-"])
        .output()
        .ok()?;
    crate::shell::from_ppm(&out.stdout)
}

fn window_picture(window: u64) -> Option<RgbImage> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let file = dir.join(format!("bread-picture-{}-{window}", std::process::id()));
    let request = json!({ "request": "picture", "window": window, "most": 480, "file": file });
    let size = knead::ask(&request);
    let bytes = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    let size = size.ok()??;
    let side = |n: &str| size[n].as_u64().and_then(|n| u32::try_from(n).ok());
    // Blue comes first, and the fourth byte means nothing.
    let pixels = bytes.ok()?;
    let pixels = pixels.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]);
    RgbImage::from_raw(side("w")?, side("h")?, pixels.collect())
}

/// Fetch the question, with a picture of everything in it. The panel is not
/// open yet, so it is in none of them.
pub fn fetch(path: &str) -> Result<(Vec<Card>, UnixStream)> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let offer: Offer = serde_json::from_str(&line)?;
    let screens = offer.screens.into_iter().map(|name| Card {
        picture: screen_picture(&name),
        answer: format!("screen:{name}"),
        app: String::new(),
        name: if is_built_in(&name) {
            "Laptop screen".into()
        } else {
            name
        },
    });
    let windows = offer.windows.into_iter().map(|w| Card {
        picture: window_picture(w.window),
        answer: format!("window:{}", w.id),
        name: if w.title.is_empty() {
            w.app.clone()
        } else {
            w.title
        },
        app: w.app,
    });
    Ok((screens.chain(windows).collect(), stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_portals_lists_are_read() {
        let text = "5:eDP-1:0:0:1920:1200;7:DVI-I-1:-1080:0:1080:1920;";
        assert_eq!(screens(text), ["eDP-1", "DVI-I-1"]);
        assert!(screens("").is_empty() && screens("99:x").is_empty());
        let text = "12[HC>]kitty[HT>]a: b[HE>]7[HA>]13[HC>]zen[HT>][HE>]8[HA>]";
        let found = windows(text);
        assert_eq!((found[0].id, found[0].window), (12, 7));
        assert_eq!(
            (found[0].title.as_str(), found[1].app.as_str()),
            ("a: b", "zen")
        );
    }
}
