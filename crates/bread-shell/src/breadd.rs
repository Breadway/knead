//! breadd's rules, and what it has seen. breadd runs them. This only edits
//! its file and asks it questions.

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::{Message, Sender, find::home};

/// breadd ignores tables it does not know, so a rule kept under this name is
/// switched off without losing it or its comments.
const OFF: &str = "rule-off";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rule {
    /// The event, without `bread.` in front.
    pub on: String,
    /// `run`, `exec` or `notify`.
    pub kind: String,
    pub what: String,
    pub off: bool,
}

pub struct Happened {
    pub event: String,
    /// Milliseconds since 1970.
    pub at: u64,
}

fn folder() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".config"))
        .join("bread")
}

fn socket() -> PathBuf {
    let set = || {
        let text = fs::read_to_string(folder().join("breadd.toml")).ok()?;
        let config: DocumentMut = text.parse().ok()?;
        let path = config.get("daemon")?.get("socket_path")?.as_str()?;
        Some(match path.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(path),
        })
    };
    let usual = || {
        let runtime = env::var_os("XDG_RUNTIME_DIR").map_or("/tmp".into(), PathBuf::from);
        runtime.join("bread/breadd.sock")
    };
    set()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(usual)
}

fn ask(method: &str, params: &Value) -> Result<Value> {
    let mut stream = UnixStream::connect(socket()).context("breadd is not running")?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let request = json!({ "id": "1", "method": method, "params": params });
    writeln!(stream, "{request}")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let mut reply: Value = serde_json::from_str(&line)?;
    match reply["error"].as_str() {
        Some(error) => Err(anyhow!("{error}")),
        None => Ok(reply["result"].take()),
    }
}

/// Everything breadd remembers from the last day, newest first.
pub fn past() -> Result<Vec<Happened>> {
    let day = 24 * 60 * 60 * 1000;
    let all = ask("events.replay", &json!({ "since_ms": day }))?;
    let all = all.as_array().into_iter().flatten().rev();
    Ok(all
        .filter_map(|e| {
            Some(Happened {
                event: e["event"].as_str()?.to_owned(),
                at: e["timestamp"].as_u64()?,
            })
        })
        .collect())
}

/// Send breadd an event, in the name of one of the apps it knows.
pub fn tell(app: &str, event: &str, data: &Value) {
    let event = json!({ "source": app, "kind": event, "data": data });
    if let Err(error) = ask("emit", &event) {
        tracing::debug!("breadd: {error}");
    }
}

fn widgets() -> Result<Vec<Value>> {
    let all = ask("widgets.list", &json!({}))?;
    Ok(all.as_array().cloned().unwrap_or_default())
}

/// Sends on what happens for as long as breadd runs, and waits for it if it
/// does not.
pub fn follow(to: Sender) {
    std::thread::spawn(move || {
        // Soon at first, since both start at login, and then rarely.
        let mut wait = 1;
        loop {
            let begun = Instant::now();
            match listen(&to) {
                Err(Stop::Shell) => return,
                Err(Stop::Breadd(error)) => tracing::debug!("breadd: {error:#}"),
                Ok(()) => {}
            }
            if to.send(Message::Breadd(None)).is_err() {
                return;
            }
            if begun.elapsed() > Duration::from_secs(60) {
                wait = 1;
            }
            std::thread::sleep(Duration::from_secs(wait));
            wait = (wait * 2).min(60);
        }
    });
}

enum Stop {
    Shell,
    Breadd(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Stop {
    fn from(error: E) -> Self {
        Self::Breadd(error.into())
    }
}

fn listen(to: &Sender) -> Result<(), Stop> {
    let mut stream = UnixStream::connect(socket())?;
    let ask =
        json!({ "id": "1", "method": "events.subscribe", "params": { "filter": "bread.**" } });
    writeln!(stream, "{ask}")?;
    let mut lines = BufReader::new(stream).lines();
    lines.next().context("no reply")??;
    let send = |message| to.send(message).map_err(|_| Stop::Shell);
    send(Message::Breadd(Some(widgets().unwrap_or_default())))?;
    for line in lines {
        let mut event: Value = serde_json::from_str(&line?)?;
        let name = event["event"].as_str().unwrap_or("").to_owned();
        if name.starts_with("bread.widget.") {
            send(Message::Breadd(Some(widgets()?)))?;
        } else {
            send(Message::Happened(name, event["data"].take()))?;
        }
    }
    Ok(())
}

/// Whether an event is one a rule waits for, by breadd's own pattern rules:
/// `*` is one word, `**` any number, and `?` one letter.
pub fn matches(pattern: &str, event: &str) -> bool {
    fn word(p: &[u8], w: &[u8]) -> bool {
        match (p.first(), w.first()) {
            (None, None) => true,
            (Some(b'*'), _) => word(&p[1..], w) || (!w.is_empty() && word(p, &w[1..])),
            (Some(b'?'), Some(_)) => word(&p[1..], &w[1..]),
            (Some(a), Some(b)) => a == b && word(&p[1..], &w[1..]),
            _ => false,
        }
    }
    fn words(p: &[&str], e: &[&str]) -> bool {
        match p.first() {
            None => e.is_empty(),
            Some(&"**") => (0..=e.len()).any(|n| words(&p[1..], &e[n..])),
            Some(first) => {
                !e.is_empty() && word(first.as_bytes(), e[0].as_bytes()) && words(&p[1..], &e[1..])
            }
        }
    }
    let split = |t: &str| t.split('.').map(ToOwned::to_owned).collect::<Vec<_>>();
    let (p, e) = (split(pattern), split(event));
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let e: Vec<&str> = e.iter().map(String::as_str).collect();
    words(&p, &e)
}

pub struct Rules {
    file: DocumentMut,
}

impl Rules {
    pub fn load() -> Result<Self> {
        let path = folder().join("rules.toml");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let file = text.parse().context("rules.toml has a mistake in it")?;
        Ok(Self { file })
    }

    /// Where each rule is, in the order they were written.
    fn places(&self) -> Vec<(&'static str, usize)> {
        let mut all = Vec::new();
        for name in ["rule", OFF] {
            let tables = self.file.get(name).and_then(Item::as_array_of_tables);
            for (i, table) in tables.into_iter().flatten().enumerate() {
                all.push((table.position(), name, i));
            }
        }
        all.sort_by_key(|(position, ..)| *position);
        all.into_iter().map(|(_, name, i)| (name, i)).collect()
    }

    fn table(&self, (name, i): (&str, usize)) -> Option<&Table> {
        self.file.get(name)?.as_array_of_tables()?.get(i)
    }

    pub fn all(&self) -> Vec<Rule> {
        let places = self.places();
        let rules = places.iter().map(|place| {
            let table = self.table(*place);
            let get = |key: &str| Some(table?.get(key)?.as_str()?.to_owned());
            let (kind, what) = ["exec", "run", "notify"]
                .iter()
                .find_map(|k| Some(((*k).to_owned(), get(k)?)))
                .unwrap_or_default();
            Rule {
                on: get("on").unwrap_or_default(),
                kind,
                what,
                off: place.0 == OFF,
            }
        });
        rules.collect()
    }

    fn list(&mut self, name: &str) -> Result<&mut ArrayOfTables> {
        let list = self
            .file
            .entry(name)
            .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
        list.as_array_of_tables_mut()
            .with_context(|| format!("{name} in rules.toml is not a list of tables"))
    }

    fn take(&mut self, n: usize) -> Result<(&'static str, Table)> {
        let (name, i) = *self.places().get(n).context("that rule is gone")?;
        let table = self
            .table((name, i))
            .cloned()
            .context("that rule is gone")?;
        let list = self.list(name)?;
        list.remove(i);
        if list.is_empty() {
            self.file.remove(name);
        }
        Ok((name, table))
    }

    pub fn flip(&mut self, n: usize) -> Result<()> {
        let (name, table) = self.take(n)?;
        let to = if name == OFF { "rule" } else { OFF };
        self.list(to)?.push(table);
        Ok(())
    }

    pub fn remove(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    pub fn add(&mut self, rule: &Rule) -> Result<()> {
        ensure!(["exec", "run", "notify"].contains(&rule.kind.as_str()));
        let mut table = Table::new();
        table["on"] = value(&rule.on);
        table[rule.kind.as_str()] = value(&rule.what);
        table.decor_mut().set_prefix("\n");
        // Last in the file, wherever the others have been moved to.
        let places = self.places();
        let last = places.iter().filter_map(|p| self.table(*p)?.position());
        table.set_position(Some(last.max().map_or(0, |p| p + 1)));
        self.list("rule")?.push(table);
        Ok(())
    }

    /// Save, and have breadd read the file again.
    pub fn save(&self) -> Result<()> {
        let path = folder().join("rules.toml");
        fs::create_dir_all(folder())?;
        // It may be a link into a folder of dotfiles.
        let path = fs::canonicalize(&path).unwrap_or(path);
        let new = path.with_extension("toml.new");
        fs::write(&new, self.file.to_string())?;
        fs::rename(new, path)?;
        ask("modules.reload", &json!({})).context("Saved, but breadd did not reload")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_as_in_breadd() {
        assert!(matches(
            "bread.device.*.connected",
            "bread.device.dock.connected"
        ));
        assert!(!matches("bread.device.*", "bread.device.dock.connected"));
        assert!(matches("bread.device.**", "bread.device.dock.connected"));
        assert!(matches("bread.device.**", "bread.device"));
        assert!(matches(
            "bread.power.?c.connected",
            "bread.power.ac.connected"
        ));
        assert!(!matches("bread.power", "bread.power.ac"));
    }

    #[test]
    fn editing_keeps_what_was_written_by_hand() {
        let text = "# My rules\n\n# Quiet please\n[[rule]]\non = \"power.ac.disconnected\"\nnotify = \"Unplugged\" # hello\n\n[[rule]]\non = \"device.dock.connected\"\nrun = \"~/dock.sh\"\n";
        let mut rules = Rules {
            file: text.parse().unwrap(),
        };
        rules.flip(0).unwrap();
        let mut rules = Rules {
            file: rules.file.to_string().parse().unwrap(),
        };
        let all = rules.all();
        assert!(all[0].off && !all[1].off, "{}", rules.file);
        assert_eq!(all[0].what, "Unplugged");
        assert!(rules.file.to_string().contains("# Quiet please"));
        rules.flip(0).unwrap();
        assert_eq!(rules.file.to_string(), text);
        let new = Rule {
            on: "lock.unlocked".into(),
            kind: "exec".into(),
            what: "echo \"hi\"".into(),
            off: false,
        };
        rules.add(&new).unwrap();
        let mut rules = Rules {
            file: rules.file.to_string().parse().unwrap(),
        };
        assert_eq!(rules.all()[2], new);
        rules.remove(1).unwrap();
        assert_eq!(rules.all().len(), 2);
        assert!(rules.file.to_string().contains("# My rules"));
    }
}
