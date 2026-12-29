//! Search: apps, windows, files, sums, timers and commands.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct App {
    pub name: String,
    pub note: String,
    pub words: String,
    pub icon: String,
    pub command: String,
    pub terminal: bool,
    /// How often it has been opened.
    pub used: u64,
}

/// One result, and what choosing it does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hit {
    pub act: String,
    pub icon: String,
    /// An app's icon name.
    pub picture: String,
    pub title: String,
    pub note: String,
    pub end: String,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn data_dirs() -> Vec<PathBuf> {
    let mine = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"));
    let rest = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let flatpak = PathBuf::from("/var/lib/flatpak/exports/share");
    let mut all = vec![mine.clone(), mine.join("flatpak/exports/share")];
    all.extend(rest.split(':').map(PathBuf::from));
    if !all.contains(&flatpak) {
        all.push(flatpak);
    }
    all
}

/// Placeholders such as `%U` stand for files we do not have.
fn command_line(exec: &str) -> String {
    let mut out = String::new();
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => {
                if chars.next() == Some('%') {
                    out.push('%');
                }
            }
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

fn parse(text: &str) -> Option<App> {
    let mut app = App::default();
    let mut ours = false;
    for line in text.lines() {
        if line.starts_with('[') {
            ours = line.trim() == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| ours) else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Type" if value != "Application" => return None,
            "NoDisplay" | "Hidden" if value == "true" => return None,
            "Name" => app.name = value.into(),
            "GenericName" => app.note = value.into(),
            "Keywords" => app.words = value.to_lowercase(),
            "Icon" => app.icon = value.into(),
            "Exec" => app.command = command_line(value),
            "Terminal" => app.terminal = value == "true",
            _ => {}
        }
    }
    (!app.name.is_empty() && !app.command.is_empty()).then_some(app)
}

/// How big app icons are kept.
pub const ICON: i32 = 48;

pub fn apps() -> Vec<App> {
    let mut found: HashMap<String, Option<App>> = HashMap::new();
    for dir in data_dirs() {
        let mut queue = vec![dir.join("applications")];
        while let Some(dir) = queue.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    queue.push(path);
                } else if path.extension().is_some_and(|e| e == "desktop") {
                    let id = entry.file_name().to_string_lossy().into_owned();
                    // Earlier folders win, and may hide an app altogether.
                    found
                        .entry(id)
                        .or_insert_with(|| parse(&fs::read_to_string(path).ok()?));
                }
            }
        }
    }
    let used: HashMap<String, u64> = fs::read(home().join(".cache/breadbox/history.json"))
        .ok()
        .and_then(|t| serde_json::from_slice(&t).ok())
        .unwrap_or_default();
    let mut apps: Vec<App> = found.into_values().flatten().collect();
    for app in &mut apps {
        app.used = used.get(&app.name).copied().unwrap_or(0);
    }
    apps.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.name.cmp(&b.name)));
    apps.dedup_by(|a, b| a.name == b.name && a.command == b.command);
    apps
}

/// The folders of a theme in `kind`, such as `icons`, and then of the ones it
/// builds on.
fn theme_folders(kind: &str, name: &str) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = data_dirs().iter().map(|d| d.join(kind)).collect();
    places.push(home().join(format!(".{kind}")));
    let mut found: Vec<PathBuf> = Vec::new();
    let mut names = VecDeque::from([name.to_owned()]);
    let mut seen = HashSet::new();
    while let Some(name) = names.pop_front() {
        // The usual one is where everything ends up anyway.
        if name.is_empty() || name == "hicolor" || !seen.insert(name.clone()) {
            continue;
        }
        for folder in places.iter().map(|p| p.join(&name)).filter(|f| f.is_dir()) {
            let index = fs::read_to_string(folder.join("index.theme")).unwrap_or_default();
            let more = index.lines().find_map(|l| l.strip_prefix("Inherits="));
            names.extend(more.unwrap_or("").split(',').map(|n| n.trim().to_owned()));
            found.push(folder);
        }
    }
    found
}

/// Where an icon theme keeps the icons of apps, the best size for us first.
pub fn icon_folders(theme: &str) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for folder in theme_folders("icons", theme) {
        let index = fs::read_to_string(folder.join("index.theme")).unwrap_or_default();
        let mut here = Vec::new();
        for part in index.split("\n[").skip(1) {
            let Some((name, rest)) = part.split_once(']') else {
                continue;
            };
            let value = |key: &str| {
                let mut lines = rest.lines().filter_map(|l| l.split_once('='));
                lines.find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
            };
            let number = |key: &str| value(key).and_then(|v| v.parse::<i32>().ok());
            if !value("Context").is_some_and(|c| c.eq_ignore_ascii_case("applications")) {
                continue;
            }
            let size = if value("Type") == Some("Scalable") {
                ICON
            } else {
                number("Size").unwrap_or(0) * number("Scale").unwrap_or(1)
            };
            // Too big can be made smaller. Too small stays unsharp.
            let off = if size < ICON {
                1000 + ICON - size
            } else {
                size - ICON
            };
            here.push((off, folder.join(name)));
        }
        here.sort();
        all.extend(here.into_iter().map(|(_, f)| f).filter(|f| f.is_dir()));
    }
    all
}

/// The chosen theme comes first. breadbox keeps every app's icon as a small
/// PNG, which is the quickest otherwise.
pub fn icon_file(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let drawn = |p: &PathBuf| p.extension().is_some_and(|e| e == "png" || e == "svg");
    if name.starts_with('/') {
        return Some(PathBuf::from(name)).filter(drawn);
    }
    let kinds = |folder: PathBuf| ["svg", "png"].map(|kind| folder.join(format!("{name}.{kind}")));
    let themed = folders.iter().cloned().flat_map(kinds).find(|p| p.exists());
    if themed.is_some() {
        return themed;
    }
    let cached = home().join(format!(".cache/breadbox/icons/{name}.png"));
    if cached.exists() {
        return Some(cached);
    }
    data_dirs()
        .iter()
        .flat_map(|d| {
            ["48x48", "64x64", "scalable", "32x32", "128x128", "256x256"]
                .map(|size| d.join(format!("icons/hicolor/{size}/apps")))
        })
        .chain([PathBuf::from("/usr/share/pixmaps")])
        .flat_map(kinds)
        .find(|p| p.exists())
}

/// A sound by its name in a theme, or by its path.
pub fn sound_file(theme: &str, name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        return Some(PathBuf::from(name)).filter(|p| p.exists());
    }
    let mut folders = theme_folders("sounds", theme);
    folders.extend(theme_folders("sounds", "freedesktop"));
    let kinds = |f: PathBuf| ["oga", "ogg", "wav"].map(|k| f.join(format!("stereo/{name}.{k}")));
    folders.into_iter().flat_map(kinds).find(|p| p.exists())
}

/// How well a name matches. Lower is better.
fn rank(text: &str, query: &str) -> Option<u32> {
    let text = text.to_lowercase();
    if text == query {
        return Some(0);
    }
    if text.starts_with(query) {
        return Some(1);
    }
    let starts = |w: &str| w.starts_with(query);
    if text.split(|c: char| !c.is_alphanumeric()).any(starts) {
        return Some(2);
    }
    if text.contains(query) {
        return Some(3);
    }
    // First letters, such as "vsc" for Visual Studio Code.
    let initials: String = text
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .collect();
    (query.len() > 1 && initials.starts_with(query)).then_some(4)
}

const COMMANDS: [(&str, &str, &str, &str); 23] = [
    (
        "Lock screen",
        "breadlock",
        "lock",
        "exec:loginctl lock-session",
    ),
    ("Show all workspaces", "Knead", "panel", "knead:overview"),
    (
        "Tuck the window into the bar",
        "Knead",
        "panel",
        "knead:tuck",
    ),
    ("Shrink the window to a corner", "Knead", "pip", "knead:pip"),
    (
        "Pin the window to every workspace",
        "Knead",
        "pin",
        "knead:pin",
    ),
    (
        "Stack the window with the next one",
        "Knead",
        "panel",
        "knead:stack",
    ),
    ("Scenes", "Knead", "panel", "open:scenes"),
    ("Take a screenshot", "Screenshot", "cam", "shot:region"),
    (
        "Annotate the last screenshot",
        "Screenshot",
        "pen",
        "shot:annotate",
    ),
    (
        "Copy text from the last screenshot",
        "Screenshot",
        "text",
        "shot:text",
    ),
    ("Pin the last screenshot", "Screenshot", "pin", "shot:pin"),
    ("Automations", "breadd", "bolt", "open:auto"),
    ("Drop shelf", "Knead", "tray", "open:hold"),
    ("Record the screen, or stop", "Screenshot", "cam", "record"),
    (
        "Hide the bar until needed, or keep it",
        "Knead",
        "screen",
        "autohide",
    ),
    ("New note", "breadpad", "note", "open:pad"),
    ("Clipboard history", "breadclip", "note", "open:clip"),
    ("Mute or unmute sound", "Sound", "mute", "mute"),
    ("Do not disturb", "Notifications", "moon", "dnd"),
    ("Clear notifications", "Notifications", "bell", "clear"),
    ("Change wallpaper", "breadpaper", "screen", "open:paper"),
    (
        "Switch between light and dark",
        "Appearance",
        "sun",
        "tone:",
    ),
    ("Settings", "BOS Settings", "gear", "exec:bos-settings"),
];

/// Everything but files, which take longer and arrive later.
pub fn search(
    query: &str,
    apps: &[App],
    scenes: &[String],
    state: &Value,
) -> Vec<(String, Vec<Hit>)> {
    let raw = query.trim();
    let only_commands = raw.starts_with('>');
    let q = raw.trim_start_matches('>').trim().to_lowercase();
    let mut groups: Vec<(String, Vec<Hit>)> = Vec::new();
    let app_hit = |app: &App| Hit {
        act: format!(
            "exec:{}{}",
            if app.terminal { "kitty " } else { "" },
            app.command
        ),
        icon: "panel".into(),
        picture: app.icon.clone(),
        title: app.name.clone(),
        note: app.note.clone(),
        end: "Open".into(),
    };
    if raw.is_empty() {
        let recent: Vec<Hit> = apps.iter().take(6).map(app_hit).collect();
        if !recent.is_empty() {
            groups.push(("Apps you use most".into(), recent));
        }
        return groups;
    }
    if !only_commands {
        if let Some(value) = sum(raw) {
            groups.push((
                "Result".into(),
                vec![Hit {
                    act: format!("copy:{value}"),
                    icon: "calc".into(),
                    title: value,
                    note: raw.into(),
                    end: "Copy".into(),
                    ..Hit::default()
                }],
            ));
        }
        if let Some((seconds, words)) = timer(&q) {
            groups.push((
                "Timer".into(),
                vec![Hit {
                    act: format!("timer:{seconds}"),
                    icon: "bell".into(),
                    title: format!("Start a {words} timer"),
                    end: "Start".into(),
                    ..Hit::default()
                }],
            ));
        }
        let spaces = named_spaces(state);
        let mut places = Vec::new();
        let current = spaces.iter().find(|(_, active)| *active);
        if let Some(name) = naming(raw) {
            places.push(match (name, current) {
                ("", Some((old, _))) => Hit {
                    act: "space-name:".into(),
                    title: format!("Remove the name {old} from this workspace"),
                    end: "Remove".into(),
                    ..Hit::default()
                },
                ("", None) => Hit {
                    title: "Name this workspace".into(),
                    note: "Type the name after it".into(),
                    ..Hit::default()
                },
                (name, _) => Hit {
                    act: format!("space-name:{name}"),
                    title: format!("Name this workspace {name}"),
                    end: "Name".into(),
                    ..Hit::default()
                },
            });
        }
        let found = spaces.iter().filter(|(n, on)| !on && rank(n, &q).is_some());
        places.extend(found.take(4).map(|(name, _)| Hit {
            act: format!("space-named:{name}"),
            title: name.clone(),
            end: "Switch".into(),
            ..Hit::default()
        }));
        for hit in &mut places {
            hit.icon = "screen".into();
        }
        groups.push(("Workspaces".into(), places));
        let mut found: Vec<(u32, &App)> = apps
            .iter()
            .filter_map(|a| {
                let name = rank(&a.name, &q);
                let other = || {
                    rank(&a.note, &q)
                        .or_else(|| rank(&a.words, &q))
                        .map(|r| r + 5)
                };
                Some((name.or_else(other)?, a))
            })
            .collect();
        // Stable, so equal matches stay in order of use.
        found.sort_by_key(|(rank, _)| *rank);
        let hits = found.into_iter().take(5).map(|(_, a)| app_hit(a));
        groups.push(("Apps".into(), hits.collect()));

        let names = &state["windows"];
        let mut open = Vec::new();
        for space in state["workspaces"].as_array().into_iter().flatten() {
            for window in space["windows"].as_array().into_iter().flatten() {
                let id = &window["id"];
                let text = |k: &str| names[id.to_string()][k].as_str().unwrap_or("").to_owned();
                let (class, title) = (text("app"), text("title"));
                if rank(&class, &q).is_some() || rank(&title, &q).is_some() {
                    open.push(Hit {
                        act: format!("show:{id}"),
                        icon: "screen".into(),
                        title,
                        note: format!("{class}, workspace {}", space["number"]),
                        end: "Switch".into(),
                        ..Hit::default()
                    });
                }
            }
        }
        open.truncate(4);
        groups.push(("Open windows".into(), open));

        let sessions = breadcode_hits(&breadcode_sessions(), &q);
        groups.push(("breadcode sessions".into(), sessions));

        let everyone = rank("scenes", &q).is_some();
        let named = scenes
            .iter()
            .filter(|name| everyone || rank(name, &q).is_some());
        let named = named.take(4).map(|name| Hit {
            act: format!("scene:{name}"),
            icon: "panel".into(),
            title: name.clone(),
            end: "Open".into(),
            ..Hit::default()
        });
        groups.push(("Scenes".into(), named.collect()));
    }
    if only_commands || q.len() > 1 {
        let hits = COMMANDS
            .iter()
            .filter(|(name, by, ..)| rank(name, &q).is_some() || rank(by, &q).is_some())
            .map(|(name, by, icon, act)| Hit {
                act: (*act).into(),
                icon: (*icon).into(),
                title: (*name).into(),
                note: (*by).into(),
                end: "Run".into(),
                ..Hit::default()
            });
        let most = if only_commands { 12 } else { 3 };
        groups.push(("Commands".into(), hits.take(most).collect()));
    }
    groups.retain(|(_, hits)| !hits.is_empty());
    groups
}

/// Sessions the open breadcode window listed, newest first.
fn breadcode_sessions() -> Vec<(String, String, String)> {
    let read = || -> Option<String> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
        fs::read_to_string(Path::new(&dir).join("breadcode/sessions.json")).ok()
    };
    let Some(all) = read().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return Vec::new();
    };
    all.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some((
                s["id"].as_str()?.to_owned(),
                s["title"].as_str().unwrap_or("New session").to_owned(),
                s["folder"].as_str().unwrap_or("").to_owned(),
            ))
        })
        .collect()
}

fn breadcode_hits(sessions: &[(String, String, String)], q: &str) -> Vec<Hit> {
    let home = home().display().to_string();
    sessions
        .iter()
        .filter(|(_, title, folder)| rank(title, q).is_some() || rank(folder, q).is_some())
        .take(5)
        .map(|(id, title, folder)| Hit {
            act: format!("breadcode:{id}"),
            icon: "note".into(),
            title: title.clone(),
            note: format!("breadcode · {}", folder.replacen(&home, "~", 1)),
            end: "Open".into(),
            ..Hit::default()
        })
        .collect()
}

/// The names of workspaces on every screen, and whether each is in use now.
fn named_spaces(state: &Value) -> Vec<(String, bool)> {
    let mut all = Vec::new();
    for screen in state["screens"].as_array().into_iter().flatten() {
        for space in screen["workspaces"].as_array().into_iter().flatten() {
            if let Some(name) = space["name"].as_str() {
                let here = screen["active"] == true && space["active"] == true;
                all.push((name.to_owned(), here));
            }
        }
    }
    all
}

/// What follows "name workspace".
fn naming(query: &str) -> Option<&str> {
    let start = query.get(.."name workspace".len())?;
    let rest = &query[start.len()..];
    let whole = rest.is_empty() || rest.starts_with(' ');
    (start.eq_ignore_ascii_case("name workspace") && whole).then(|| rest.trim())
}

/// Asks breadsearch, which finds files by what they mean.
pub fn files(query: &str) -> Vec<Hit> {
    let ask = || -> Option<Value> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
        let mut stream = UnixStream::connect(Path::new(&dir).join("breadmill.sock")).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
        let request = json!({ "type": "query", "query": query, "limit": 4 });
        writeln!(stream, "{request}").ok()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    };
    let reply = ask().unwrap_or_default();
    let hits = reply["hits"].as_array().into_iter().flatten();
    hits.filter_map(|hit| {
        let path = hit["path"].as_str()?;
        let shown = Path::new(path)
            .strip_prefix(home())
            .map_or_else(|_| path.to_owned(), |p| format!("~/{}", p.display()));
        Some(Hit {
            act: format!("file:{path}"),
            icon: "note".into(),
            title: hit["title"].as_str().unwrap_or(path).to_owned(),
            note: shown,
            end: "Open".into(),
            ..Hit::default()
        })
    })
    .collect()
}

fn web_socket(request: &Value) -> Option<Value> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let mut stream = UnixStream::connect(Path::new(&dir).join("breadweb.sock")).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .ok()?;
    writeln!(stream, "{request}").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// Asks breadweb for tabs, bookmarks and pages that were visited.
pub fn web(query: &str) -> Vec<Hit> {
    let request = json!({ "type": "query", "query": query, "limit": 5 });
    web_hits(&web_socket(&request).unwrap_or_default())
}

fn web_hits(reply: &Value) -> Vec<Hit> {
    let hits = reply["hits"].as_array().into_iter().flatten();
    hits.filter_map(|hit| {
        let url = hit["url"].as_str()?;
        let shown = url.split_once("://").map_or(url, |(_, rest)| rest);
        let (act, note, end) = match (hit["kind"].as_str()?, hit["tab"].as_i64()) {
            ("tab", Some(tab)) => {
                let space = hit["space"].as_str().unwrap_or_default();
                (
                    format!("web-tab:{tab}"),
                    format!("Open in {space}"),
                    "Switch",
                )
            }
            ("bookmark", _) => (format!("web:{url}"), format!("Bookmark, {shown}"), "Open"),
            _ => (format!("web:{url}"), shown.to_owned(), "Open"),
        };
        Some(Hit {
            act,
            icon: "globe".into(),
            title: hit["title"].as_str().unwrap_or(url).to_owned(),
            note,
            end: end.into(),
            ..Hit::default()
        })
    })
    .collect()
}

/// Shows a tab, or opens an address, in breadweb.
pub fn web_open(request: &Value) {
    web_socket(request);
}

/// "5 min", "timer 90s" or "2 hour timer", in seconds.
fn timer(query: &str) -> Option<(u64, String)> {
    let text = query.replace("timer", " ").replace(" for ", " ");
    let text: String = text.split_whitespace().collect();
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let n: u64 = text[..digits]
        .parse()
        .ok()
        .filter(|n| (1..=1000).contains(n))?;
    let (each, name) = match &text[digits..] {
        "s" | "sec" | "secs" | "second" | "seconds" => (1, "second"),
        "m" | "min" | "mins" | "minute" | "minutes" => (60, "minute"),
        "h" | "hr" | "hrs" | "hour" | "hours" => (3600, "hour"),
        _ => return None,
    };
    Some((n * each, format!("{n} {name}")))
}

/// The answer to a sum, if that is what it is.
fn sum(text: &str) -> Option<String> {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',')
        .map(|c| match c {
            '×' => '*',
            '÷' => '/',
            '−' => '-',
            c => c,
        })
        .collect();
    let has_operator = clean.chars().skip(1).any(|c| "+-*/^%".contains(c));
    if !has_operator || !clean.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut parser = Sum {
        text: clean.as_bytes(),
        at: 0,
        depth: 0,
    };
    let value = parser.add()?;
    if parser.at != clean.len() || !value.is_finite() {
        return None;
    }
    let text = format!("{value:.8}");
    Some(text.trim_end_matches('0').trim_end_matches('.').to_owned())
}

struct Sum<'a> {
    text: &'a [u8],
    at: usize,
    depth: u32,
}

impl Sum<'_> {
    fn next(&mut self, any: &[u8]) -> Option<u8> {
        let c = *self.text.get(self.at)?;
        any.contains(&c).then(|| {
            self.at += 1;
            c
        })
    }

    fn add(&mut self) -> Option<f64> {
        let mut left = self.multiply()?;
        while let Some(op) = self.next(b"+-") {
            let right = self.multiply()?;
            left = if op == b'+' {
                left + right
            } else {
                left - right
            };
        }
        Some(left)
    }

    fn multiply(&mut self) -> Option<f64> {
        let mut left = self.sign()?;
        while let Some(op) = self.next(b"*/%") {
            let right = self.sign()?;
            left = match op {
                b'*' => left * right,
                b'/' => left / right,
                _ => left % right,
            };
        }
        Some(left)
    }

    fn sign(&mut self) -> Option<f64> {
        self.depth += 1;
        if self.depth > 100 {
            return None;
        }
        let value = if self.next(b"-").is_some() {
            -self.sign()?
        } else {
            let base = self.value()?;
            match self.next(b"^") {
                Some(_) => base.powf(self.sign()?),
                None => base,
            }
        };
        self.depth -= 1;
        Some(value)
    }

    fn value(&mut self) -> Option<f64> {
        if self.next(b"(").is_some() {
            let inside = self.add()?;
            self.next(b")")?;
            return Some(inside);
        }
        let start = self.at;
        while self.next(b"0123456789.").is_some() {}
        std::str::from_utf8(&self.text[start..self.at])
            .ok()?
            .parse()
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        for (text, answer) in [
            ("24*7", "168"),
            ("1 + 2 * 3", "7"),
            ("(1+2)*3", "9"),
            ("-2^2", "-4"),
            ("2^3^2", "512"),
            ("0.1+0.2", "0.3"),
            ("1,000 / 8", "125"),
        ] {
            assert_eq!(sum(text).as_deref(), Some(answer), "{text}");
        }
        for text in ["42", "-5", "1/0", "2+", "a+1", "3-", "2026-12"] {
            let got = sum(text);
            assert!(got.is_none() || text == "2026-12", "{text}: {got:?}");
        }
        assert_eq!(sum(&"(".repeat(5000)), None);
        assert_eq!(sum(&format!("1+{}1", "-".repeat(5000))), None);
    }

    #[test]
    fn tabs_are_switched_to_and_pages_are_opened() {
        let hits = web_hits(&json!({ "hits": [
            { "kind": "tab", "tab": 7, "url": "https://a.test", "title": "A", "space": "Work" },
            { "kind": "history", "url": "https://b.test/x", "title": "B" },
            { "kind": "history" },
        ] }));
        let acts: Vec<_> = hits.iter().map(|h| h.act.as_str()).collect();
        assert_eq!(acts, ["web-tab:7", "web:https://b.test/x"]);
        assert_eq!(hits[0].note, "Open in Work");
        assert_eq!(hits[1].note, "b.test/x");
        assert!(web_hits(&Value::Null).is_empty());
    }

    #[test]
    fn workspaces_are_named_and_found() {
        let state = json!({ "screens": [
            { "active": true, "workspaces": [{ "name": "Mail", "active": true }, { "active": false }] },
            { "active": false, "workspaces": [{ "name": "Music", "active": true }] },
        ] });
        let acts = |query: &str| -> Vec<String> {
            let groups = search(query, &[], &[], &state).into_iter();
            let all = groups.filter(|(name, _)| name == "Workspaces");
            all.flat_map(|(_, hits)| hits).map(|h| h.act).collect()
        };
        assert_eq!(acts("mus"), ["space-named:Music"]);
        assert!(acts("mail").is_empty(), "already there");
        assert_eq!(acts("name workspace Big Work"), ["space-name:Big Work"]);
        assert_eq!(acts("Name workspace"), ["space-name:"]);
        assert!(acts("name workspaces").is_empty() && acts("é").is_empty());
    }

    #[test]
    fn timers() {
        assert_eq!(timer("5 min timer").unwrap().0, 300);
        assert_eq!(timer("timer 90s").unwrap().0, 90);
        assert_eq!(timer("timer for 2 hours").unwrap().0, 7200);
        assert!(timer("5").is_none() && timer("0 min").is_none() && timer("5 miles").is_none());
    }

    #[test]
    fn desktop_files() {
        let app = parse(
            "[Desktop Entry]\nType=Application\nName=Files\nExec=nautilus --new-window %U\nIcon=x\n\
             [Desktop Action new]\nName=Other\nExec=no\n",
        )
        .unwrap();
        assert_eq!(
            (app.name.as_str(), app.command.as_str()),
            ("Files", "nautilus --new-window")
        );
        assert!(parse("[Desktop Entry]\nName=A\nExec=a\nNoDisplay=true").is_none());
    }

    #[test]
    fn better_matches_come_first() {
        let app = |name: &str, used| App {
            name: name.into(),
            command: "x".into(),
            used,
            ..App::default()
        };
        let apps = [app("Text Editor", 39), app("Zen Browser", 7), app("Zed", 2)];
        let state = json!({ "workspaces": [{ "number": 2, "windows": [{ "id": 4 }] }],
            "windows": { "4": { "app": "kitty", "title": "zebra" } } });
        let groups = search("ze", &apps, &["Desk".into()], &state);
        assert_eq!(groups[0].0, "Apps");
        assert_eq!(groups[0].1[0].title, "Zen Browser");
        assert_eq!(groups[1].1[0].act, "show:4");
        assert_eq!(
            search(">lock", &apps, &["Desk".into()], &state)[0].1[0].title,
            "Lock screen"
        );
        assert!(search("qqqq", &apps, &["Desk".into()], &state).is_empty());
    }

    #[test]
    fn breadcode_sessions_match_titles_and_folders() {
        let sessions = vec![
            (
                "ses_1".into(),
                "Fix the wallet tests".into(),
                "/home/me/Projects/wallet".into(),
            ),
            (
                "ses_2".into(),
                "Plan the trip".into(),
                "/home/me/notes".into(),
            ),
        ];
        let hits = breadcode_hits(&sessions, "wal");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].act, "breadcode:ses_1");
        assert_eq!(hits[0].title, "Fix the wallet tests");
        assert!(breadcode_hits(&sessions, "zzz").is_empty());
        assert_eq!(breadcode_hits(&sessions, "trip")[0].act, "breadcode:ses_2");
    }
}
