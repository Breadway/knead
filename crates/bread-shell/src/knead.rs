//! Talks to Knead over its socket.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use knead_ipc::{Event, Reply};
use serde_json::{Value, json};

use crate::{Message, Sender};

fn connect() -> Result<UnixStream> {
    let path = std::env::var_os("KNEAD_SOCKET").context("KNEAD_SOCKET is not set")?;
    Ok(UnixStream::connect(path)?)
}

pub fn ask(request: &Value) -> Result<Option<Value>> {
    let mut stream = connect()?;
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let reply: Reply = serde_json::from_str(&line)?;
    if reply.ok {
        Ok(reply.data)
    } else {
        Err(anyhow!(reply.error.unwrap_or_default()))
    }
}

/// Carry out an action, written as in `binds.json`.
pub fn act(mut action: Value) {
    action["request"] = json!("do");
    if let Err(error) = ask(&action) {
        tracing::warn!("{action}: {error}");
    }
}

/// Sends everything Knead says, and ends when it does.
pub fn listen(to: Sender) {
    std::thread::spawn(move || {
        let follow = || -> Result<()> {
            let mut stream = connect()?;
            writeln!(stream, r#"{{"request":"subscribe"}}"#)?;
            let mut lines = BufReader::new(stream).lines();
            let first: Reply = serde_json::from_str(&lines.next().context("no reply")??)?;
            let _ = to.send(Message::Knead(Event {
                event: "state".into(),
                data: first.data.unwrap_or_default(),
            }));
            for line in lines {
                let event = serde_json::from_str(&line?)?;
                if to.send(Message::Knead(event)).is_err() {
                    return Ok(());
                }
            }
            Ok(())
        };
        if let Err(error) = follow() {
            tracing::warn!("lost Knead: {error}");
        }
        let _ = to.send(Message::Gone);
    });
}
