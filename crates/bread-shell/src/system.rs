//! Reads the machine: sound, network, Bluetooth, power and media.
//!
//! Nothing polls while idle. D-Bus and the sound server say when something
//! changed, and only then is it read again.

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    os::{fd::FromRawFd, unix::process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
};

use serde_json::Value;

use crate::{Message, Sender};

/// Output of a program, or nothing if it is missing, fails or hangs.
pub fn run(command: &[&str]) -> Option<String> {
    let out = Command::new("timeout")
        .arg("5")
        .args(command)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn read(path: impl Into<PathBuf>) -> Option<String> {
    Some(fs::read_to_string(path.into()).ok()?.trim().to_owned())
}

fn number(path: PathBuf) -> Option<f64> {
    read(path)?.parse().ok()
}

fn list(dir: &str) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut paths: Vec<_> = entries.map(|e| e.path()).collect();
    paths.sort();
    paths
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Sound {
    pub volume: f32,
    pub muted: bool,
    /// Name, description and whether it is in use.
    pub sinks: Vec<(String, String, bool)>,
}

pub fn volume() -> Option<(f32, bool)> {
    let text = run(&["wpctl", "get-volume", "@DEFAULT_AUDIO_SINK@"])?;
    let level: f32 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(((level * 100.0).round(), text.contains("MUTED")))
}

pub fn sound() -> Option<Sound> {
    let (volume, muted) = volume()?;
    let current = run(&["pactl", "get-default-sink"]).unwrap_or_default();
    let all: Value = run(&["pactl", "-f", "json", "list", "sinks"])
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let sinks = all.as_array().into_iter().flatten().filter_map(|s| {
        let name = s["name"].as_str()?.to_owned();
        let on = name == current;
        Some((name, s["description"].as_str()?.to_owned(), on))
    });
    Some(Sound {
        volume,
        muted,
        sinks: sinks.collect(),
    })
}

pub fn brightness() -> Option<f32> {
    let light = list("/sys/class/backlight").into_iter().next()?;
    let (now, most) = (
        number(light.join("brightness"))?,
        number(light.join("max_brightness"))?,
    );
    Some((now / most * 100.0).round() as f32)
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Battery {
    pub percent: f64,
    pub plugged: bool,
    pub watts: f64,
    pub hours: Option<f64>,
}

pub fn battery() -> Option<Battery> {
    let all = list("/sys/class/power_supply");
    let kind = |p: &PathBuf, k: &str| read(p.join("type")).as_deref() == Some(k);
    let cell = all
        .iter()
        .find(|p| kind(p, "Battery") && read(p.join("scope")).as_deref() != Some("Device"))?;
    let get = |name: &str| number(cell.join(name));
    let volts = get("voltage_now").unwrap_or(0.0) / 1e6;
    let watts = get("power_now")
        .map(|w| w / 1e6)
        .or_else(|| get("current_now").map(|a| a / 1e6 * volts))
        .unwrap_or(0.0);
    let left = get("energy_now")
        .map(|e| e / 1e6)
        .or_else(|| get("charge_now").map(|c| c / 1e6 * volts));
    let plugged = read(cell.join("status")).as_deref() != Some("Discharging");
    Some(Battery {
        percent: get("capacity")?,
        plugged,
        watts,
        hours: left.filter(|_| !plugged && watts > 0.5).map(|e| e / watts),
    })
}

/// Counters that only mean something compared with the last reading.
#[derive(Debug, Default, Clone)]
pub struct Load {
    cpu: (f64, f64),
    net: (f64, f64),
    at: Option<std::time::Instant>,
    pub busy: f64,
    pub down: f64,
    pub up: f64,
    /// Used and total, in GiB.
    pub memory: (f64, f64),
}

impl Load {
    pub fn sample(&mut self) {
        let stat = read("/proc/stat").unwrap_or_default();
        let ticks: Vec<f64> = stat
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .skip(1)
            .take(8)
            .filter_map(|t| t.parse().ok())
            .collect();
        let total: f64 = ticks.iter().sum();
        let idle = ticks.get(3).unwrap_or(&0.0) + ticks.get(4).unwrap_or(&0.0);
        if total > self.cpu.0 {
            self.busy = (1.0 - (idle - self.cpu.1) / (total - self.cpu.0)) * 100.0;
        }
        self.cpu = (total, idle);

        let mut net = (0.0, 0.0);
        // Only real hardware, or tunnels would count everything twice.
        for card in list("/sys/class/net") {
            if card.join("device").exists() {
                net.0 += number(card.join("statistics/rx_bytes")).unwrap_or(0.0);
                net.1 += number(card.join("statistics/tx_bytes")).unwrap_or(0.0);
            }
        }
        let now = std::time::Instant::now();
        if let Some(before) = self.at.replace(now) {
            let seconds = now.duration_since(before).as_secs_f64().max(0.1);
            self.down = ((net.0 - self.net.0) / seconds / 1e6).max(0.0);
            self.up = ((net.1 - self.net.1) / seconds / 1e6).max(0.0);
        }
        self.net = net;

        let info = read("/proc/meminfo").unwrap_or_default();
        let field = |name: &str| -> f64 {
            info.lines()
                .find_map(|l| {
                    l.strip_prefix(name)?
                        .split_whitespace()
                        .nth(1)?
                        .parse()
                        .ok()
                })
                .unwrap_or(0.0)
                / 1_048_576.0
        };
        let total = field("MemTotal");
        self.memory = (total - field("MemAvailable"), total);
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Network {
    pub name: String,
    pub signal: u32,
    pub secured: bool,
    pub saved: bool,
    pub active: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Wifi {
    pub on: bool,
    pub address: String,
    pub networks: Vec<Network>,
}

/// nmcli separates with colons, and escapes the ones inside names.
fn fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.last_mut().unwrap().extend(chars.next()),
            ':' => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

pub fn wifi_on() -> bool {
    run(&["nmcli", "-t", "radio", "wifi"]).as_deref() == Some("enabled")
}

pub fn wifi(rescan: bool) -> Wifi {
    if !wifi_on() {
        return Wifi::default();
    }
    let saved: Vec<String> = run(&["nmcli", "-t", "-f", "NAME,TYPE", "connection"])
        .unwrap_or_default()
        .lines()
        .map(fields)
        .filter(|f| f.get(1).is_some_and(|t| t == "802-11-wireless"))
        .map(|f| f[0].clone())
        .collect();
    let scan = if rescan { "auto" } else { "no" };
    let found = run(&[
        "nmcli",
        "-t",
        "-f",
        "ACTIVE,SSID,SIGNAL,SECURITY",
        "dev",
        "wifi",
        "list",
        "--rescan",
        scan,
    ])
    .unwrap_or_default();
    let mut networks: Vec<Network> = Vec::new();
    for f in found.lines().map(fields).filter(|f| f.len() == 4) {
        let network = Network {
            active: f[0] == "yes",
            saved: saved.contains(&f[1]),
            signal: f[2].parse().unwrap_or(0),
            secured: !f[3].is_empty(),
            name: f[1].clone(),
        };
        // One network is often sent from several places.
        match networks.iter_mut().find(|n| n.name == network.name) {
            Some(old) => {
                old.active |= network.active;
                old.signal = old.signal.max(network.signal);
            }
            None if !network.name.is_empty() => networks.push(network),
            None => {}
        }
    }
    networks.sort_by_key(|n| (!n.active, !n.saved, std::cmp::Reverse(n.signal)));
    let address = run(&["nmcli", "-t", "-f", "DEVICE,TYPE,STATE", "dev"])
        .unwrap_or_default()
        .lines()
        .map(fields)
        .find(|f| f.len() > 2 && f[1] == "wifi" && f[2] == "connected")
        .and_then(|f| run(&["nmcli", "-g", "IP4.ADDRESS", "dev", "show", &f[0]]))
        .unwrap_or_default();
    Wifi {
        on: true,
        address: address.split(['/', '|']).next().unwrap_or("").trim().into(),
        networks,
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Device {
    pub address: String,
    pub name: String,
    pub connected: bool,
    pub battery: Option<String>,
}

pub fn bluetooth_on() -> bool {
    run(&["bluetoothctl", "show"]).is_some_and(|t| t.contains("Powered: yes"))
}

pub fn bluetooth() -> (bool, Vec<Device>) {
    if !bluetooth_on() {
        return (false, Vec::new());
    }
    let named = |which: &str| -> Vec<(String, String)> {
        run(&["bluetoothctl", "devices", which])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix("Device ")?.split_once(' '))
            .map(|(a, n)| (a.to_owned(), n.to_owned()))
            .collect()
    };
    let connected = named("Connected");
    let mut devices: Vec<Device> = named("Paired")
        .into_iter()
        .map(|(address, name)| {
            let on = connected.iter().any(|(a, _)| *a == address);
            let battery = on
                .then(|| run(&["bluetoothctl", "info", &address]))
                .flatten()
                .and_then(|info| {
                    let line = info.lines().find(|l| l.contains("Battery Percentage"))?;
                    Some(line.split(['(', ')']).nth(1)?.to_owned())
                });
            Device {
                address,
                name,
                connected: on,
                battery,
            }
        })
        .collect();
    devices.sort_by_key(|d| !d.connected);
    (true, devices)
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Media {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// In seconds. Streams have no length.
    pub position: f64,
    pub length: f64,
}

pub fn media() -> Option<Media> {
    let format =
        "{{status}}\u{1f}{{title}}\u{1f}{{artist}}\u{1f}{{position}}\u{1f}{{mpris:length}}";
    let text = run(&["playerctl", "metadata", "--format", format])?;
    let f: Vec<&str> = text.split('\u{1f}').collect();
    let micros = |i: usize| f.get(i).and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0) / 1e6;
    let title = f.get(1).filter(|t| !t.is_empty())?;
    (f[0] != "Stopped").then(|| Media {
        title: (*title).to_owned(),
        artist: f.get(2).copied().unwrap_or("").to_owned(),
        playing: f[0] == "Playing",
        position: micros(3),
        length: micros(4),
    })
}

/// What a change was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Topic {
    Sound,
    Wifi,
    Bluetooth,
    Battery,
    Media,
}

/// Whether a message from the kernel is about a screen's light. Some are named
/// after the screen, so only the kind of device can be relied on.
fn is_light(message: &[u8]) -> bool {
    message
        .split(|b| *b == 0)
        .any(|part| part == b"SUBSYSTEM=backlight")
}

/// Tell when the kernel says that the brightness has changed.
fn watch_light(to: Sender) {
    std::thread::spawn(move || {
        // SAFETY: the address is a plain struct of the size given, and the
        // socket belongs to `socket` from here on.
        let socket = unsafe {
            let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
            let fd = libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_KOBJECT_UEVENT);
            if fd < 0 {
                return;
            }
            let mut address = std::mem::zeroed::<libc::sockaddr_nl>();
            address.nl_family = libc::AF_NETLINK as u16;
            address.nl_groups = 1;
            let size = std::mem::size_of_val(&address) as u32;
            if libc::bind(fd, (&raw const address).cast(), size) < 0 {
                libc::close(fd);
                return;
            }
            File::from_raw_fd(fd)
        };
        let mut last = brightness();
        let mut text = [0; 8192];
        while let Ok(n) = (&socket).read(&mut text) {
            let now = if is_light(&text[..n]) {
                brightness()
            } else {
                last
            };
            if now != last
                && let Some(level) = now
                && to.send(Message::Lit(level)).is_err()
            {
                return;
            }
            last = now;
        }
    });
}

/// Watch for changes on threads that sleep until there is one.
pub fn watch(to: &Sender) {
    watch_light(to.clone());
    let sender = to.clone();
    std::thread::spawn(move || {
        let mut command = Command::new("pactl");
        // SAFETY: this only makes a system call, which is allowed between
        // starting a process and running its program.
        unsafe {
            command.pre_exec(|| {
                // Or it would stay behind if this process is killed.
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let child = command
            .arg("subscribe")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn();
        let Some(out) = child.ok().and_then(|c| c.stdout) else {
            return;
        };
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let ours = line.contains("on sink #") || line.contains("on server");
            if ours && sender.changed(Topic::Sound).is_err() {
                return;
            }
        }
    });
    let system = [
        ("org.freedesktop.NetworkManager", Topic::Wifi),
        ("org.bluez.Device1", Topic::Bluetooth),
        ("org.bluez.Adapter1", Topic::Bluetooth),
        ("org.freedesktop.UPower.Device", Topic::Battery),
    ];
    follow(to, false, &system);
    follow(to, true, &[("org.mpris.MediaPlayer2.Player", Topic::Media)]);
}

/// Properties of these interfaces changing, on one connection.
fn follow(to: &Sender, session: bool, topics: &[(&'static str, Topic)]) {
    let (to, topics) = (to.clone(), topics.to_vec());
    std::thread::spawn(move || {
        let watch = || -> zbus::Result<()> {
            use zbus::blocking::{Connection, MessageIterator, fdo::DBusProxy};
            let bus = if session {
                Connection::session()?
            } else {
                Connection::system()?
            };
            let rules = DBusProxy::new(&bus)?;
            for (interface, _) in &topics {
                let rule = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface("org.freedesktop.DBus.Properties")?
                    .member("PropertiesChanged")?
                    .arg(0, *interface)?
                    .build();
                rules.add_match_rule(rule)?;
            }
            for message in MessageIterator::from(&bus) {
                let message = message?;
                let body = message.body();
                let Ok((interface, _, _)) = body.deserialize::<(
                    &str,
                    std::collections::HashMap<&str, zbus::zvariant::Value>,
                    Vec<&str>,
                )>() else {
                    continue;
                };
                let topic = topics.iter().find(|(name, _)| *name == interface);
                if topic.is_some_and(|(_, topic)| to.changed(*topic).is_err()) {
                    return Ok(());
                }
            }
            Ok(())
        };
        if let Err(error) = watch() {
            tracing::debug!("not watching D-Bus: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lights_are_known_whatever_they_are_called() {
        let laptop = b"change@/devices/pci0000:00/drm/card1/card1-eDP-1/amdgpu_bl1\0ACTION=change\0SUBSYSTEM=backlight\0";
        assert!(is_light(laptop));
        assert!(!is_light(b"change@/devices/x/backlight/y\0SUBSYSTEM=drm\0"));
    }

    #[test]
    fn network_names_may_hold_colons() {
        assert_eq!(fields(r"yes:a\:b:70:WPA2"), ["yes", "a:b", "70", "WPA2"]);
        assert_eq!(fields(r"no:back\\slash::"), ["no", r"back\slash", "", ""]);
    }
}
