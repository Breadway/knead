//! Knead, the Bread OS compositor.

mod capture;
mod handlers;
mod input;
mod ipc;
mod layers;
mod lock;
mod scene;
mod scenes;
mod scripts;
mod state;
mod wallpaper;

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    process::ExitCode,
};

use anyhow::{Context, Result, bail};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use state::Knead;

const USAGE: &str = "Usage:
  knead [COMMAND...]   Run in a window, and start COMMAND inside it
  knead msg JSON       Send one request to a running Knead";

/// By default the allocator holds on to big blocks once it has seen a few, so
/// reading one wallpaper would cost tens of megabytes for good.
fn give_memory_back() {
    // SAFETY: called before there are any other threads.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 * 1024);
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

fn main() -> ExitCode {
    give_memory_back();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("msg") => message(&args[1..]),
        _ => run(&args),
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("knead: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: &[String]) -> Result<ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("KNEAD_LOG")
                .unwrap_or_else(|_| "knead=info,knead_core=info,knead_render=info,warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        bail!("Knead only runs in a window for now, so start it from a desktop");
    }
    let mut events: EventLoop<Knead> = EventLoop::try_new()?;
    let mut state = Knead::new(&events, Display::new()?)?;
    state.start_shell();
    if !command.is_empty() {
        state.spawn(command);
    }
    events.run(None, &mut state, Knead::after_events)?;
    Ok(ExitCode::SUCCESS)
}

/// The Knead this was started in, or else any that is running: breadd runs
/// commands from outside.
fn connect() -> Result<UnixStream> {
    if let Some(path) = std::env::var_os("KNEAD_SOCKET") {
        return UnixStream::connect(&path)
            .with_context(|| format!("could not reach Knead at {}", path.display()));
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    let files = std::fs::read_dir(dir)?.flatten().map(|f| f.path());
    files
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.starts_with("knead-") && name.ends_with(".sock")
        })
        .find_map(|p| UnixStream::connect(p).ok())
        .context("Knead is not running")
}

fn message(args: &[String]) -> Result<ExitCode> {
    let [json] = args else { bail!("{USAGE}") };
    let mut stream = connect()?;
    writeln!(stream, "{}", json.trim())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    print!("{line}");
    let reply: knead_ipc::Reply = serde_json::from_str(&line).context("bad reply")?;
    Ok(if reply.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
