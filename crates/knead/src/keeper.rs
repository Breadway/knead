//! Starts Knead again when it crashes. The keeper is a second, very small
//! process that does nothing but wait for the first.

use std::{
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Command, ExitCode, ExitStatus},
    sync::OnceLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

use crate::session;

/// Set for the Knead that is being looked after.
const KEPT: &str = "KNEAD_KEPT";
/// Set when it takes over from one that crashed.
const RECOVER: &str = "KNEAD_RECOVER";
/// Set for an app that is opened again after a crash.
pub(crate) const RESUME: &str = "KNEAD_RESUME";
/// This many crashes, each soon after the last, and it is given up.
const TRIES: u32 = 4;
const SOON: Duration = Duration::from_secs(30);

/// Set once in the keeper itself.
static KEEPER: OnceLock<u32> = OnceLock::new();

/// What is meant for this Knead alone. An app that got these could start
/// another one, which would take itself for one that is looked after, or for
/// one coming back after a crash.
const OURS: [&str; 3] = [KEPT, RECOVER, RESUME];

/// The keeper's process, if there is one.
pub fn pid() -> Option<u32> {
    let kept = || std::env::var(KEPT).ok()?.parse().ok();
    KEEPER.get().copied().or_else(kept)
}

pub fn recovering() -> bool {
    std::env::var_os(RECOVER).is_some()
}

/// Not after several crashes, in case an app is the cause.
pub fn reopen() -> bool {
    std::env::var(RECOVER).is_ok_and(|v| v == "apps")
}

/// A crash, and not a request to stop. Running out of memory ends in SIGKILL.
fn crashed(status: ExitStatus) -> bool {
    const PANIC: i32 = 101;
    match status.signal() {
        Some(signal) => [
            libc::SIGSEGV,
            libc::SIGABRT,
            libc::SIGBUS,
            libc::SIGILL,
            libc::SIGFPE,
            libc::SIGKILL,
        ]
        .contains(&signal),
        None => status.code() == Some(PANIC),
    }
}

/// Run Knead with these arguments until it ends by itself. `without` is used
/// after a crash, when the apps come from the saved session instead.
pub fn keep(args: &[String], without: &[String]) -> Result<ExitCode> {
    // Read now, since the file may be replaced by an update later.
    let program = std::env::current_exe()?;
    let ours = *KEEPER.get_or_init(std::process::id);
    // Between two runs the console is a plain one, where these would end the
    // keeper and leave a shell behind.
    for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP] {
        // SAFETY: ignoring a signal has no other effect.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
    session::forget();
    let mut quick = 0;
    let mut again = false;
    loop {
        let begun = Instant::now();
        let mut command = Command::new(&program);
        command
            .args(if again { without } else { args })
            .env(KEPT, ours.to_string());
        if again {
            command.env(RECOVER, if quick < 3 { "apps" } else { "lock" });
        }
        // SAFETY: both only change the new process, and may be called between
        // fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let status = command.status().context("could not start Knead")?;
        // From the keyboard, which must not get past the lock.
        let typed = [Some(libc::SIGINT), Some(libc::SIGQUIT)].contains(&status.signal());
        if !crashed(status) && !(typed && session::was_locked()) {
            session::forget();
            return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
        }
        quick = if begun.elapsed() < SOON { quick + 1 } else { 1 };
        eprintln!("knead: it crashed ({status})");
        // Whoever is at a locked screen must not be handed a console instead.
        if quick >= TRIES && !session::was_locked() {
            eprintln!("knead: it keeps crashing, so it will not be started again");
            session::forget();
            return Ok(ExitCode::FAILURE);
        }
        std::thread::sleep(Duration::from_millis(200 << quick.min(5)));
        again = true;
    }
}

/// Start a program without what is only for us.
pub fn without_ours(command: &mut Command) -> &mut Command {
    for name in OURS {
        command.env_remove(name);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_crashes_are_started_again() {
        let ended = |raw| crashed(ExitStatus::from_raw(raw));
        assert!(ended(libc::SIGSEGV) && ended(libc::SIGKILL) && ended(101 << 8));
        assert!(!ended(0) && !ended(1 << 8) && !ended(libc::SIGTERM));
    }
}
