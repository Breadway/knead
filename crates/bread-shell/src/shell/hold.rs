//! The drop shelf: files, text and pictures held in the bar.

use std::{
    fs,
    path::{Path, PathBuf},
};

use slint::ComponentHandle;

use super::{HostOf, Shell, copy, item, renew, short};
use crate::{Ghost, Theme, host::Payload, host::component};

const MOST: usize = 30;

#[derive(Debug, Clone, PartialEq)]
pub enum Thing {
    File(PathBuf),
    Text(String),
}

#[derive(Default)]
pub struct Held {
    /// Newest first.
    things: Vec<(u32, Thing)>,
    next: u32,
    /// What is being dragged out.
    out: Option<(u32, Ghost)>,
}

fn unescape(text: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = text.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        match code.and_then(|c| u8::from_str_radix(c, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    std::ffi::OsString::from_vec(out).into()
}

fn escape(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(*byte));
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// What was in a drop.
fn things(kind: &str, bytes: Vec<u8>) -> Vec<Thing> {
    if let Some(ending) = kind.strip_prefix("image/") {
        return keep_picture(ending, &bytes).into_iter().collect();
    }
    let text = String::from_utf8_lossy(&bytes);
    if kind != "text/uri-list" {
        let text = text.trim_matches('\0').trim();
        return (!text.is_empty())
            .then(|| Thing::Text(text.to_owned()))
            .into_iter()
            .collect();
    }
    let lines = text.lines().map(str::trim);
    lines
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| match line.strip_prefix("file://") {
            // There may be a computer's name before the path.
            Some(rest) => Thing::File(unescape(&rest[rest.find('/').unwrap_or(0)..])),
            None => Thing::Text(line.to_owned()),
        })
        .collect()
}

/// A picture that is not a file yet becomes one.
fn keep_picture(ending: &str, bytes: &[u8]) -> Option<Thing> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("bread-held");
    fs::create_dir_all(&dir).ok()?;
    let name = chrono::Local::now().format("Picture %H-%M-%S%.3f");
    let path = dir.join(format!("{name}.{ending}"));
    fs::write(&path, bytes).ok()?;
    Some(Thing::File(path))
}

impl Thing {
    fn icon(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::File(path) if path.is_dir() => "folder",
            Self::File(path) if super::paper::is_picture(path) => "cam",
            Self::File(_) => "note",
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Text(text) => short(&text.split_whitespace().collect::<Vec<_>>().join(" "), 60),
            Self::File(path) => path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        }
    }

    fn offers(&self) -> Vec<(String, Payload)> {
        let text = |t: &str| Payload::Bytes(t.as_bytes().to_vec());
        let plain = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
        match self {
            Self::Text(t) => plain.map(|kind| (kind.to_owned(), text(t))).to_vec(),
            Self::File(path) => {
                let uri = format!("{}\r\n", escape(path));
                let mut offers = vec![("text/uri-list".to_owned(), text(&uri))];
                let ending = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                let picture = match ending.to_lowercase().as_str() {
                    "png" => Some("image/png"),
                    "jpg" | "jpeg" => Some("image/jpeg"),
                    _ => None,
                };
                offers.extend(picture.map(|k| (k.to_owned(), Payload::File(path.clone()))));
                // A terminal gets the path.
                let path = path.display().to_string();
                offers.extend(plain.map(|kind| (kind.to_owned(), text(&path))));
                offers
            }
        }
    }
}

impl Shell {
    pub(super) fn dropped(&mut self, host: &mut HostOf, kind: &str, bytes: Vec<u8>) {
        for thing in things(kind, bytes) {
            self.held.things.retain(|(_, t)| *t != thing);
            self.held.next += 1;
            self.held.things.insert(0, (self.held.next, thing));
        }
        self.held.things.truncate(MOST);
        self.count_held(host);
    }

    fn count_held(&mut self, host: &mut HostOf) {
        self.bar.set_held(self.held.things.len() as i32);
        if self.view == "hold" {
            self.refresh(host);
        }
    }

    pub(super) fn fill_held(&self) {
        let rows = self.held.things.iter().map(|(id, thing)| crate::Item {
            note: match thing {
                Thing::Text(_) => "Text".into(),
                Thing::File(path) => {
                    let folder = path.parent().unwrap_or(path).display().to_string();
                    let home = crate::find::home().display().to_string();
                    folder.replacen(&home, "~", 1).into()
                }
            },
            ..item(id.to_string(), thing.icon(), &thing.name())
        });
        self.panel
            .set_held(renew(self.panel.get_held(), rows.collect()));
    }

    pub(super) fn hold_act(&mut self, host: &mut HostOf, verb: &str, id: &str) {
        let id = id.parse().unwrap_or(0);
        let found = self.held.things.iter().find(|(i, _)| *i == id);
        let thing = found.map(|(_, t)| t.clone());
        match (verb, thing) {
            ("hold-clear", _) => {
                self.held.things.clear();
                self.count_held(host);
            }
            ("hold-drop", _) => {
                self.held.things.retain(|(i, _)| *i != id);
                self.count_held(host);
            }
            ("hold-copy", Some(thing)) => {
                match thing {
                    Thing::Text(text) => copy(None, text.as_bytes()),
                    Thing::File(path) => copy(Some("text/uri-list"), escape(&path).as_bytes()),
                }
                self.close(host);
            }
            ("hold-drag", Some(thing)) => self.drag_held(host, id, &thing),
            _ => {}
        }
    }

    fn drag_held(&mut self, host: &mut HostOf, id: u32, thing: &Thing) {
        let made = component(Ghost::new).and_then(|(ghost, window)| {
            Self::paint(&ghost.global::<Theme>(), super::dressed(&self.look, "bar"));
            ghost.set_sign(thing.icon().into());
            ghost.set_text(short(&thing.name(), 32).into());
            ghost.show()?;
            Ok((ghost, window))
        });
        let (ghost, window) = match made {
            Ok(made) => made,
            Err(error) => return tracing::warn!("drag: {error}"),
        };
        let size = (ghost.get_wide().ceil() as u32).clamp(40, 400);
        if host.drag_out(thing.offers(), &window, (size, 38)) {
            self.held.out = Some((id, ghost));
            // Out of the way of the windows below.
            self.close(host);
        }
    }

    /// `taken` if an app accepted it.
    pub(super) fn drag_ended(&mut self, host: &mut HostOf, taken: bool) {
        if let Some((id, ghost)) = self.held.out.take() {
            let _ = ghost.hide();
            if taken {
                self.held.things.retain(|(i, _)| *i != id);
            }
            self.count_held(host);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_survive_the_round_trip() {
        for name in ["/a/plain.txt", "/tmp/50% off & más.md", "/x/new\nline"] {
            let uri = escape(Path::new(name));
            assert!(uri.is_ascii() && !uri.contains([' ', '\n']), "{uri}");
            let list = format!("# a comment\r\n{uri}\r\n");
            let found = things("text/uri-list", list.into_bytes());
            assert_eq!(found, [Thing::File(name.into())]);
        }
    }

    #[test]
    fn links_and_odd_text_are_text() {
        let found = things("text/uri-list", b"https://bos.breadway.dev\r\n".to_vec());
        assert_eq!(found, [Thing::Text("https://bos.breadway.dev".into())]);
        assert!(things("text/plain", b" \n".to_vec()).is_empty());
        assert_eq!(unescape("/a%2"), PathBuf::from("/a%2"));
        assert_eq!(unescape("/a%zz\u{e9}"), PathBuf::from("/a%zz\u{e9}"));
        let host = things("text/uri-list", b"file://hermes/etc/fstab".to_vec());
        assert_eq!(host, [Thing::File("/etc/fstab".into())]);
    }
}
