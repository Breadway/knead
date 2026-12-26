//! Starts what belongs to a login: the pieces every BOS desktop needs, and the
//! programs listed in `autostart.json`.

use std::{os::unix::net::UnixStream, path::PathBuf, process::Command};

use tracing::{info, warn};

use crate::{scripts::json_dir, state::Knead};

/// Needed by every session, whatever the user has chosen to start.
const CORE: [&str; 7] = [
    "bread-theme generate",
    "gsettings set org.gnome.desktop.interface color-scheme prefer-dark",
    "gsettings set org.gnome.desktop.interface gtk-theme Adwaita-dark",
    "gsettings set org.gnome.desktop.interface icon-theme Papirus-Dark",
    "gsettings set org.gnome.desktop.interface cursor-theme Bibata-Modern-Ice",
    "gsettings set org.gnome.desktop.interface cursor-size 24",
    "if command -v bread-polkit >/dev/null; then exec bread-polkit; \
     else exec /usr/lib/polkit-gnome/polkit-gnome-authentication-agent-1; fi",
];

/// Services started by systemd are told where the desktop is, and those that
/// need one are started.
const TAKE_OVER: &str = "systemctl --user unset-environment HYPRLAND_INSTANCE_SIGNATURE; \
     dbus-update-activation-environment --systemd \
     WAYLAND_DISPLAY XDG_CURRENT_DESKTOP KNEAD_SOCKET DISPLAY; \
     systemctl --user restart breadd; systemctl --user restart breadclipd";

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
        let Some(path) = json_dir().map(|d| d.join("autostart.json")) else {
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
