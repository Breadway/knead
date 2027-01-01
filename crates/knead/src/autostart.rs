//! Starts what belongs to a login: the pieces every BOS desktop needs, and the
//! programs listed in `autostart.json`.

use std::{os::unix::net::UnixStream, path::PathBuf, process::Command};

use tracing::{info, warn};

use crate::{scripts::config_file, state::Knead};

/// Needed by every session, whatever the user has chosen to start.
const CORE: [&str; 7] = [
    "bread-theme generate",
    "gsettings set org.gnome.desktop.interface color-scheme prefer-dark",
    "gsettings set org.gnome.desktop.interface gtk-theme Adwaita-dark",
    "gsettings set org.gnome.desktop.interface icon-theme Papirus-Dark",
    "gsettings set org.gnome.desktop.interface cursor-theme Bibata-Modern-Ice",
    "gsettings set org.gnome.desktop.interface cursor-size 24",
    "if command -v bread-auth >/dev/null; then exec bread-auth; \
     elif command -v bread-polkit >/dev/null; then exec bread-polkit; \
     else exec /usr/lib/polkit-gnome/polkit-gnome-authentication-agent-1; fi",
];

/// Services started by systemd are told where the desktop is, and those that
/// need one are started. The portals start again when an app asks for them.
const TAKE_OVER: &str = "systemctl --user unset-environment HYPRLAND_INSTANCE_SIGNATURE; \
     dbus-update-activation-environment --systemd \
     WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE KNEAD_SOCKET DISPLAY; \
     systemctl --user restart breadd; systemctl --user restart breadclipd; \
     systemctl --user restart breadpadd; \
     systemctl --user stop xdg-desktop-portal-hyprland xdg-desktop-portal-gtk xdg-desktop-portal";

impl Knead {
    /// Once per login. In a window the desktop outside has done all this, so
    /// only a test asks for the list there.
    pub fn autostart(&self) {
        let login = self.tty.is_some();
        if !login && std::env::var_os("KNEAD_AUTOSTART").is_none() {
            return;
        }
        let start = |command: &str| self.spawn(&["sh".into(), "-c".into(), command.into()]);
        let mut alone = true;
        if login {
            CORE.into_iter().for_each(start);
            alone = !another_desktop(&self.socket.to_string_lossy());
            if alone {
                start(TAKE_OVER);
            }
        }
        let Some(path) = config_file("autostart.json") else {
            return;
        };
        let listed = match std::fs::read_to_string(&path) {
            Ok(text) => knead_core::config::parse_autostart(&text),
            Err(error) => {
                warn!("{}: {error}", path.display());
                return;
            }
        };
        match listed {
            Ok((mut commands, left_out)) => {
                // The other desktop started the rest, but each needs its own
                // way to notice that nobody is there.
                if !alone {
                    info!("another desktop is running, so most programs are left to it");
                    commands.retain(|c| c.trim() == "hypridle");
                }
                if crate::keeper::recovering() {
                    // The apps from before the crash open after this, so they
                    // are not in /proc yet.
                    let mut running = running();
                    running.extend(self.opening_commands());
                    commands.retain(|c| !running.iter().any(|r| is_running(c, r)));
                }
                info!(started = commands.len(), ?left_out, "autostart");
                commands.iter().for_each(|c| start(c));
            }
            Err(error) => warn!("autostart.json: {error}"),
        }
    }
}

impl Knead {
    /// Without this, services would look for Knead in the next desktop too.
    pub fn hand_back(&self) {
        if self.tty.is_some() && !another_desktop(&self.socket.to_string_lossy()) {
            let _ = Command::new("systemctl")
                .args(["--user", "unset-environment"])
                .args(["KNEAD_SOCKET", "WAYLAND_DISPLAY", "DISPLAY"])
                .status();
        }
    }
}

/// Whether the services belong to a desktop on another console that is still
/// running.
fn another_desktop(ours: &str) -> bool {
    let Ok(said) = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
    else {
        return false;
    };
    let said = String::from_utf8_lossy(&said.stdout);
    let Some(theirs) = said
        .lines()
        .find_map(|line| line.strip_prefix("WAYLAND_DISPLAY="))
    else {
        return false;
    };
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    theirs != ours && UnixStream::connect(PathBuf::from(dir).join(theirs)).is_ok()
}

/// The command line of every process of this user.
fn running() -> Vec<String> {
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(|p| {
        let line = std::fs::read(p.path().join("cmdline")).ok()?;
        let line = String::from_utf8_lossy(&line).replace('\0', " ");
        Some(line.trim().to_owned())
    })
    .filter(|line| !line.is_empty())
    .collect()
}

/// Whether a process is what a command in `autostart.json` started. The shells
/// around it make way for the last program they run.
fn is_running(command: &str, process: &str) -> bool {
    let command = command.trim().trim_end_matches(['\'', '"']);
    let Some(before) = command.strip_suffix(process) else {
        return false;
    };
    before.is_empty() || before.ends_with([' ', '/'])
}

#[cfg(test)]
mod tests {
    use super::is_running;

    #[test]
    fn what_survived_a_crash_is_recognised() {
        let wrapped = "bash -c 'command -v breadlock >/dev/null && exec breadlock listen'";
        assert!(is_running(wrapped, "breadlock listen"));
        assert!(is_running("hypridle", "hypridle"));
        assert!(!is_running("hypridle", "idle"));
        assert!(!is_running(wrapped, "breadlock"));
    }
}
