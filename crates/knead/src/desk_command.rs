//! `knead desk`: desktops for agents and scripts, from the command line.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Command, ExitCode},
};

use anyhow::{Context, Result, anyhow, bail};
use knead_ipc::Reply;
use serde_json::{Value, json};

use crate::agents::control_socket;

const USAGE: &str = "Usage:
  knead desk new NAME [--size 1920x1200] [--scale 1]
                               Open a desktop that no screen shows
  knead desk run NAME COMMAND...
                               Run a program there, and wait for it to end
  knead desk list              The desktops there are
  knead desk windows NAME      Its windows, with their ids and places
  knead desk click NAME X Y [left|right|middle] [TIMES]
  knead desk point NAME X Y    Move its pointer
  knead desk drag NAME X Y TO_X TO_Y
  knead desk scroll NAME X Y DOWN [RIGHT]
                               In steps of a wheel. Up and left are below zero
  knead desk type NAME TEXT
  knead desk key NAME KEYS     Such as ctrl+s or enter
  knead desk shot NAME FILE [WINDOW]
                               A PNG of the desktop, or of one window
  knead desk ask NAME TEXT     Ask the user for something, and wait. Fails if
                               the answer is no
  knead desk pause NAME        Stop whoever uses it. The user still can
  knead desk resume NAME
  knead desk enter NAME        Go into it on the whole screen, with your own
                               mouse and keyboard. Super+Escape leaves
  knead desk leave
  knead desk msg NAME JSON     Send it any other request
  knead desk close NAME        Close it, and everything in it
Places are pixels in the picture that shot makes.";

fn ask(mut stream: UnixStream, request: &Value) -> Result<Option<Value>> {
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let reply: Reply = serde_json::from_str(&line).context("Knead did not answer")?;
    if !reply.ok {
        bail!(
            "{}",
            reply.error.unwrap_or_else(|| "it did not work".into())
        );
    }
    Ok(reply.data)
}

fn there(name: &str) -> Result<UnixStream> {
    UnixStream::connect(control_socket(name)?)
        .map_err(|_| anyhow!("there is no desktop called \"{name}\""))
}

fn number(text: &str) -> Result<f64> {
    text.parse().with_context(|| format!("{text} is no number"))
}

fn whole(text: &str) -> Result<i32> {
    text.parse()
        .with_context(|| format!("{text} is no whole number"))
}

fn new(name: &str, mut options: &[&str]) -> Result<Value> {
    let mut request = json!({ "request": "open_desk", "name": name });
    while let [option, value, rest @ ..] = options {
        match *option {
            "--size" => {
                let size = value.split_once('x');
                let (w, h) = size.context("a size looks like 1920x1200")?;
                request["size"] = json!([whole(w)?, whole(h)?]);
            }
            "--scale" => request["scale"] = json!(number(value)?),
            other => bail!("unknown option {other}\n{USAGE}"),
        }
        options = rest;
    }
    if let [left] = options {
        bail!("{left} needs a value");
    }
    Ok(request)
}

/// Become the program, so that its output, its end and the folder it runs in
/// are those of this command.
fn run(connect: &dyn Fn() -> Result<UnixStream>, name: &str, command: &[&str]) -> Result<ExitCode> {
    let all = ask(connect()?, &json!({ "request": "desks" }))?.unwrap_or_default();
    let mut all = all.as_array().into_iter().flatten();
    let desk = all.find(|d| d["name"] == name);
    let desk = desk.with_context(|| format!("there is no desktop called \"{name}\""))?;
    let env = desk["env"].as_object().into_iter().flatten();
    let error = Command::new(command[0])
        .args(&command[1..])
        .envs(env.filter_map(|(key, value)| Some((key, value.as_str()?))))
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .exec();
    Err(error).with_context(|| format!("could not start {}", command[0]))
}

/// `connect` reaches the user's Knead.
pub fn desk(args: &[String], connect: &dyn Fn() -> Result<UnixStream>) -> Result<ExitCode> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (stream, request) = match args[..] {
        ["list"] => (connect()?, json!({ "request": "desks" })),
        ["new", name, ref options @ ..] => (connect()?, new(name, options)?),
        ["close", name] => (connect()?, json!({ "request": "close_desk", "name": name })),
        ["run", name, ref command @ ..] if !command.is_empty() => {
            return run(connect, name, command);
        }
        ["pause", name] => (
            connect()?,
            json!({ "request": "hold_desk", "name": name, "hold": "paused" }),
        ),
        ["resume", name] => (
            connect()?,
            json!({ "request": "hold_desk", "name": name, "hold": null }),
        ),
        ["enter", name] => (connect()?, json!({ "request": "visit_desk", "name": name })),
        ["leave"] => (connect()?, json!({ "request": "leave_desk" })),
        ["ask", name, text] => (
            there(name)?,
            json!({ "request": "need_user", "text": text }),
        ),
        ["windows", name] => (there(name)?, json!({ "request": "state" })),
        ["point", name, x, y] => (
            there(name)?,
            json!({ "request": "point", "x": number(x)?, "y": number(y)? }),
        ),
        ["click", name, x, y, ref how @ ..] if how.len() <= 2 => {
            let mut request = json!({ "request": "click", "x": number(x)?, "y": number(y)? });
            for word in how {
                match word.parse::<u32>() {
                    Ok(times) => request["times"] = json!(times),
                    Err(_) => request["button"] = json!(word),
                }
            }
            (there(name)?, request)
        }
        ["drag", name, x, y, to_x, to_y] => (
            there(name)?,
            json!({ "request": "drag", "from": [number(x)?, number(y)?],
                "to": [number(to_x)?, number(to_y)?] }),
        ),
        ["scroll", name, x, y, down, ref right @ ..] if right.len() <= 1 => {
            let right = right.first().map_or(Ok(0), |r| whole(r))?;
            (
                there(name)?,
                json!({ "request": "scroll", "x": number(x)?, "y": number(y)?,
                    "down": whole(down)?, "right": right }),
            )
        }
        ["type", name, text] => (there(name)?, json!({ "request": "type", "text": text })),
        ["key", name, keys] => (there(name)?, json!({ "request": "press", "keys": keys })),
        ["shot", name, file, ref window @ ..] if window.len() <= 1 => {
            let file = std::path::absolute(file)?;
            let mut request = json!({ "request": "shot", "file": file });
            if let Some(window) = window.first() {
                request["window"] = json!(whole(window)?);
            }
            (there(name)?, request)
        }
        ["msg", name, text] => (
            there(name)?,
            serde_json::from_str(text).context("that is not JSON")?,
        ),
        _ => bail!("{USAGE}"),
    };
    let windows = args[0] == "windows";
    if let Some(data) = ask(stream, &request)? {
        println!("{}", if windows { list_of(&data) } else { data });
    }
    Ok(ExitCode::SUCCESS)
}

/// The windows in what a desktop says about itself.
fn list_of(state: &Value) -> Value {
    let spaces = state["workspaces"].as_array().into_iter().flatten();
    let windows = spaces.flat_map(|s| {
        let shown = s["active"] == true;
        let windows = s["windows"].as_array().into_iter().flatten();
        windows.map(move |w| (shown, w))
    });
    windows
        .map(|(shown, w)| {
            let about = &state["windows"][w["id"].to_string()];
            json!({ "id": w["id"], "app": about["app"], "title": about["title"],
                "rect": w["rect"], "focused": w["focused"], "shown": shown })
        })
        .collect()
}
