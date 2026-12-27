//! What breadweb is downloading. It tells us as it goes, so nothing is asked
//! while there is nothing to show.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

use serde::Deserialize;
use serde_json::json;

use crate::{Message, Sender};

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Download {
    pub name: String,
    /// How much there is, in words.
    pub note: String,
    pub received: u64,
    /// 0 if the server did not say.
    pub total: u64,
    pub paused: bool,
}

#[derive(Deserialize)]
struct News {
    downloads: Vec<Download>,
}

/// How far all of them are together, if that is known.
pub fn part(all: &[Download]) -> Option<f32> {
    let total: u64 = all.iter().map(|d| d.total).sum();
    let received: u64 = all.iter().map(|d| d.received).sum();
    let known = total > 0 && all.iter().all(|d| d.total > 0);
    known.then(|| (received as f32 / total as f32).clamp(0.0, 1.0))
}

/// Sends on what breadweb says until it closes.
pub fn follow(to: Sender) {
    std::thread::spawn(move || {
        // Its window may be there before it listens.
        for _ in 0..5 {
            if let Some(stream) = connect() {
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    let Ok(news) = serde_json::from_str::<News>(&line) else {
                        break;
                    };
                    if to.send(Message::Downloads(news.downloads)).is_err() {
                        return;
                    }
                }
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let _ = to.send(Message::Downloads(Vec::new()));
    });
}

fn connect() -> Option<UnixStream> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let mut stream = UnixStream::connect(Path::new(&dir).join("breadweb.sock")).ok()?;
    writeln!(stream, "{}", json!({ "type": "follow" })).ok()?;
    Some(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_only_told_if_known() {
        let one = |received, total| Download {
            received,
            total,
            ..Download::default()
        };
        assert_eq!(part(&[one(1, 4)]), Some(0.25));
        assert_eq!(part(&[one(1, 4), one(3, 4)]), Some(0.5));
        assert_eq!(part(&[one(1, 4), one(3, 0)]), None);
        assert_eq!(part(&[]), None);
    }
}
