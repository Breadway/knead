//! Knead, the Bread OS compositor.

mod agents;
mod aim;
mod apart;
mod asks;
mod autostart;
mod away;
mod capture;
mod colour;
mod desk;
mod desk_command;
mod focus;
mod handlers;
mod hands;
mod input;
mod ipc;
mod keeper;
mod keys;
mod layers;
mod lock;
mod monitors;
mod names;
mod night;
mod pen;
mod rules;
mod sandbox;
mod scene;
mod scenes;
mod scripts;
mod session;
mod share;
mod sleep;
mod slow;
mod state;
mod touch;
mod tty;
mod turn;
mod typing;
mod visit;
mod wallpaper;
mod x11;

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use smithay::reexports::{
    calloop::{EventLoop, LoopSignal},
    wayland_server::Display,
};

use state::{Home, Knead};

const USAGE: &str = "Usage:
  knead [--quit-after SECONDS] [COMMAND...]
                       Run, and start COMMAND inside. This opens a window on a
                       desktop, and uses the whole screen on a console, where
                       Ctrl+Alt+Backspace quits
  knead --login COMMAND...
                       Show only the login screen that COMMAND opens, and end
                       when it does. For greetd: see data/knead-greeter
  knead msg JSON       Send one request to a running Knead
  knead screen on|off  Turn every screen on or off
  knead desk ...       Desktops for agents and scripts: see knead desk help
  knead -V|--version   Print the version";

/// By default the allocator holds on to big blocks once it has seen a few, so
/// reading one wallpaper would cost tens of megabytes for good.
fn give_memory_back() {
    // SAFETY: called before there are any other threads.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 * 1024);
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

/// Let breadd know of a panic, so that the user can report it. The message stays
/// out of it, since it can quote what the user has open.
fn report_panics() {
    use bread_utils::bug::panic::{Config, configure};
    configure(Config {
        app: "knead".into(),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        socket: bread_shared::resolve_socket_path(),
        include_message: false,
    });
}

fn main() -> ExitCode {
    give_memory_back();
    report_panics();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            println!("knead {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("msg") => message(&args[1..]),
        Some("desk") => desk_command::desk(&args[1..], &connect),
        // Short enough for hypridle's config, which has trouble with braces.
        Some("screen") => match args.get(1).map(String::as_str) {
            Some("on") => message(&[r#"{"request":"screens","on":true}"#.into()]),
            Some("off") => message(&[r#"{"request":"screens","on":false}"#.into()]),
            _ => Err(anyhow!("{USAGE}")),
        },
        // greetd starts it again if it crashes.
        Some("--login") if args.len() > 1 => login(&args[1..]),
        Some("--login") => Err(anyhow!("{USAGE}")),
        // Anything else starting with a dash would be run as a program, and
        // a whole desktop would open around the mistake.
        Some(option) if option.starts_with('-') && option != "--quit-after" => {
            Err(anyhow!("unknown option {option}\n{USAGE}"))
        }
        first if keeper::pid().is_none() && wants_keeper() => {
            let limited = first == Some("--quit-after");
            keeper::keep(
                &args,
                if limited {
                    args.get(..2).unwrap_or(&args)
                } else {
                    &[]
                },
            )
        }
        Some("--quit-after") => match args.get(1).and_then(|n| n.parse().ok()) {
            Some(seconds) => run(&args[2..], Some(Duration::from_secs(seconds))),
            None => Err(anyhow!("{USAGE}")),
        },
        _ => run(&args, None),
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("knead: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// For tests on a real screen. This is a thread, so that it works even if
/// everything else has stopped: a console cannot be left while it is stuck.
fn quit_after(wait: Duration, signal: LoopSignal) {
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        eprintln!("knead: time is up");
        signal.stop();
        signal.wakeup();
        std::thread::sleep(Duration::from_secs(3));
        eprintln!("knead: it did not stop by itself");
        // SAFETY: this ends the process without running anything else.
        unsafe { libc::_exit(1) };
    });
}

fn on_console() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|v: std::ffi::OsString| !v.is_empty());
    !set("WAYLAND_DISPLAY") && !set("DISPLAY")
}

/// In a window a crash only closes the window, except in a test.
fn wants_keeper() -> bool {
    match std::env::var("KNEAD_KEEP") {
        Ok(asked) => asked == "1",
        Err(_) => on_console(),
    }
}

fn logging() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("KNEAD_LOG")
                .unwrap_or_else(|_| "knead=info,knead_core=info,knead_render=info,warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
}

fn run(command: &[String], limit: Option<Duration>) -> Result<ExitCode> {
    logging();
    let on_console = on_console();
    let mut events: EventLoop<Knead> = EventLoop::try_new()?;
    if let Some(wait) = limit {
        quit_after(wait, events.get_signal());
    }
    let home = Home::of(on_console);
    let mut state = Knead::new(&events, Display::new()?, home, false)?;
    state.listen_for_x11();
    if on_console {
        sleep::listen(&events.handle());
    }
    if keeper::recovering() {
        state.recover();
    }
    state.restore_names();
    state.start_shell();
    state.autostart();
    state.open_reopened();
    if let Some(wait) = limit {
        state.warn_before_end(wait);
    }
    if !command.is_empty() {
        state.spawn(command);
    }
    let ended = events.run(None, &mut state, Knead::after_events);
    state.close_desks();
    state.end_x11();
    state.hand_back();
    ended?;
    Ok(ExitCode::SUCCESS)
}

/// Whoever is there has not logged in, so nothing but the login screen may run:
/// no keys of ours, no scripts and no bar.
fn login(command: &[String]) -> Result<ExitCode> {
    logging();
    let mut events: EventLoop<Knead> = EventLoop::try_new()?;
    let mut state = Knead::new(&events, Display::new()?, Home::of(on_console()), true)?;
    let mut child = state.start_login(command)?;
    let signal = events.get_signal();
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tell.send(child.wait());
        signal.stop();
        signal.wakeup();
    });
    events.run(None, &mut state, Knead::after_events)?;
    // Nothing if Knead was stopped first.
    match told.try_recv() {
        Ok(Ok(status)) if !status.success() => bail!("the login screen failed: {status}"),
        _ => Ok(ExitCode::SUCCESS),
    }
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
