//! breadclip's history and breadpad's notes. Their daemons are asked, and the
//! files of those apps are only used where a daemon is too old or not there.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeDelta, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

use crate::find::home;

fn data(app: &str) -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/share"))
        .join(app)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Clip {
    pub id: i64,
    pub text: String,
    pub image: Option<PathBuf>,
    pub kind: String,
    pub age: i64,
    pub pinned: bool,
}

/// Asks the daemon of `app`. Returns nothing if it is not there or too old to
/// be asked.
fn ask(app: &str, request: &Value) -> Option<Result<Value>> {
    let folder = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let mut stream = UnixStream::connect(folder.join(format!("{app}.sock"))).ok()?;
    let mut talk = || -> Result<Value> {
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(format!("{request}\n").as_bytes())?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        let answer: Value = serde_json::from_str(&line)?;
        let why = answer["error"].as_str().unwrap_or("it was refused");
        anyhow::ensure!(answer["ok"] == true, "{why}");
        Ok(answer)
    };
    Some(talk())
}

fn from_answer(answer: &Value, now: i64) -> Vec<Clip> {
    let entries = answer["entries"].as_array().into_iter().flatten();
    let clip = |e: &Value| {
        Some(Clip {
            id: e["id"].as_i64()?,
            age: now - e["time"].as_i64()?,
            kind: e["mime"].as_str()?.to_owned(),
            text: e["text"].as_str().unwrap_or_default().to_owned(),
            image: e["image"].as_str().map(PathBuf::from),
            pinned: e["pinned"] == true,
        })
    };
    entries.filter_map(clip).collect()
}

/// Never creates the file: that is breadclip's job.
fn history() -> Result<Connection> {
    let db = Connection::open_with_flags(
        data("breadclip").join("history.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    db.busy_timeout(Duration::from_secs(2))?;
    Ok(db)
}

pub fn clips() -> Vec<Clip> {
    let read = || -> Result<Vec<Clip>> {
        if let Some(answer) = ask("breadclip", &json!({ "type": "list", "limit": 200 })) {
            return Ok(from_answer(&answer?, Utc::now().timestamp()));
        }
        let db = history()?;
        let mut rows = db.prepare(
            "SELECT id, timestamp, mime_type, content, image_path, pinned FROM history
             WHERE is_primary = 0 ORDER BY pinned DESC, timestamp DESC, id DESC LIMIT 200",
        )?;
        let now = Utc::now().timestamp();
        let clips = rows.query_map([], |row| {
            Ok(Clip {
                id: row.get(0)?,
                age: now - row.get::<_, i64>(1)?,
                kind: row.get(2)?,
                text: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                image: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                pinned: row.get(5)?,
            })
        })?;
        Ok(clips.collect::<rusqlite::Result<_>>()?)
    };
    read().unwrap_or_else(|error| {
        tracing::debug!("no clipboard history: {error}");
        Vec::new()
    })
}

pub fn pin(id: i64, pinned: bool) -> Result<()> {
    if let Some(answer) = ask(
        "breadclip",
        &json!({ "type": "pin", "id": id, "pinned": pinned }),
    ) {
        return answer.map(drop);
    }
    history()?.execute(
        "UPDATE history SET pinned = ?1 WHERE id = ?2",
        params![pinned, id],
    )?;
    Ok(())
}

pub fn forget(clip: &Clip) -> Result<()> {
    if let Some(answer) = ask("breadclip", &json!({ "type": "delete", "id": clip.id })) {
        return answer.map(drop);
    }
    history()?.execute("DELETE FROM history WHERE id = ?1", [clip.id])?;
    if let Some(image) = &clip.image {
        let _ = fs::remove_file(image);
    }
    Ok(())
}

pub fn age(seconds: i64) -> String {
    match seconds {
        ..60 => "Just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Note {
    pub kind: String,
    pub body: String,
    pub time: Option<DateTime<Local>>,
}

const TASKS: [&str; 13] = [
    "buy", "fix", "call", "email", "finish", "write", "clean", "book", "send", "test", "update",
    "pack", "make",
];

fn clock(word: &str) -> Option<NaiveTime> {
    let word = word.to_lowercase();
    let (digits, half) = if let Some(d) = word.strip_suffix("pm") {
        (d, Some(12))
    } else if let Some(d) = word.strip_suffix("am") {
        (d, Some(0))
    } else {
        (word.as_str(), None)
    };
    let (hour, minute) = digits.split_once(':').unwrap_or((digits, "0"));
    let (mut hour, minute): (u32, u32) = (hour.parse().ok()?, minute.parse().ok()?);
    if let Some(add) = half {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + add;
    }
    NaiveTime::from_hms_opt(hour, minute, 0)
}

/// A note that breadpad has kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Kept {
    pub id: String,
    pub body: String,
    pub kind: String,
    /// When it reminds, with any snooze.
    pub time: Option<DateTime<Local>>,
    pub repeats: bool,
    pub done: bool,
    /// When it was finished, or else written.
    pub since: i64,
}

fn from_notes(answer: &Value) -> Vec<Kept> {
    let when = |v: &Value| DateTime::parse_from_rfc3339(v.as_str()?).ok();
    let notes = answer["notes"].as_array().into_iter().flatten();
    let kept = |n: &Value| {
        Some(Kept {
            id: n["id"].as_str()?.to_owned(),
            body: n["body"].as_str()?.to_owned(),
            kind: n["type"].as_str()?.to_owned(),
            time: when(&n["snoozed_until"])
                .or_else(|| when(&n["time"]))
                .map(|t| t.with_timezone(&Local)),
            repeats: n["rrule"].is_string(),
            done: n["done"] == true,
            since: when(&n["completed"])
                .or_else(|| when(&n["created"]))
                .map_or(0, |t| t.timestamp_millis()),
        })
    };
    notes.filter_map(kept).collect()
}

pub fn notes() -> Result<Vec<Kept>> {
    let list = json!({ "type": "list" });
    let mut answer = ask("breadpad", &list);
    if answer.is_none() {
        let start = ["--user", "start", "breadpadd"];
        let _ = Command::new("systemctl").args(start).status();
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(80));
            answer = ask("breadpad", &list);
            if answer.is_some() {
                break;
            }
        }
    }
    let answer = answer.context("breadpadd does not run. Is breadpad up to date?")??;
    Ok(from_notes(&answer))
}

/// A reminder that went off.
#[derive(Debug, Clone, PartialEq)]
pub struct Due {
    pub id: String,
    pub body: String,
    pub at: DateTime<Local>,
    pub repeats: bool,
    /// What a snooze is called, and until when it is.
    pub snooze: Vec<(String, String)>,
}

fn from_due(event: &Value) -> Option<Due> {
    let note = &event["note"];
    let snooze = event["snooze"].as_array().into_iter().flatten();
    let choice = |s: &Value| {
        Some((
            s["label"].as_str()?.to_owned(),
            s["until"].as_str()?.to_owned(),
        ))
    };
    Some(Due {
        id: note["id"].as_str()?.to_owned(),
        body: note["body"].as_str()?.to_owned(),
        at: DateTime::parse_from_rfc3339(event["at"].as_str()?)
            .ok()?
            .with_timezone(&Local),
        repeats: note["rrule"].is_string(),
        snooze: snooze.filter_map(choice).collect(),
    })
}

/// Sends on each reminder that goes off. breadpad shows no window of its own
/// for as long as this listens.
pub fn follow(to: crate::Sender) {
    std::thread::spawn(move || {
        let mut wait = 1;
        loop {
            let begun = Instant::now();
            if listen(&to).is_none() {
                return;
            }
            // Often only at first: both start at login.
            if begun.elapsed() > Duration::from_secs(60) {
                wait = 1;
            }
            std::thread::sleep(Duration::from_secs(wait));
            wait = (wait * 2).min(60);
        }
    });
}

/// Returns nothing once the shell is gone.
fn listen(to: &crate::Sender) -> Option<()> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let Ok(mut stream) = UnixStream::connect(folder.join("breadpad.sock")) else {
        return Some(());
    };
    if stream.write_all(b"{\"type\":\"follow\"}\n").is_err() {
        return Some(());
    }
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let event = serde_json::from_str(&line).unwrap_or_default();
        if let Some(due) = from_due(&event) {
            to.send(crate::Message::Due(due)).ok()?;
        }
    }
    Some(())
}

pub fn snooze(id: &str, until: &str) -> Result<()> {
    tell(&json!({ "type": "snooze", "id": id, "until": until }))
}

/// What is wanted, in the order to show it: what is due first, then the newest.
pub fn chosen<'a>(notes: &'a [Kept], which: &str, query: &str) -> Vec<&'a Kept> {
    let query = query.to_lowercase();
    let wanted = |n: &&Kept| {
        let right = match which {
            "Done" => n.done,
            "Upcoming" => !n.done && n.time.is_some(),
            _ => !n.done,
        };
        right && (n.body.to_lowercase().contains(&query) || n.kind.contains(&query))
    };
    let mut all: Vec<&Kept> = notes.iter().filter(wanted).collect();
    all.sort_by_key(|n| {
        let time = n
            .time
            .filter(|_| !n.done)
            .map_or(i64::MAX, |t| t.timestamp());
        (time, -n.since)
    });
    all
}

/// A time in few words, to go on a sentence with.
pub fn day(time: DateTime<Local>, now: DateTime<Local>) -> String {
    let clock = time.format("%H:%M");
    match (time.date_naive() - now.date_naive()).num_days() {
        -1 => format!("yesterday at {clock}"),
        0 => format!("today at {clock}"),
        1 => format!("tomorrow at {clock}"),
        2..=6 => format!("{} at {clock}", time.format("%A")),
        _ if time.year() == now.year() => format!("{} at {clock}", time.format("%-d %B")),
        _ => format!("{} at {clock}", time.format("%-d %B %Y")),
    }
}

fn tell(request: &Value) -> Result<()> {
    let answer = ask("breadpad", request).context("breadpadd is not running")??;
    if let Some(why) = answer["warning"].as_str() {
        anyhow::bail!("{why}");
    }
    Ok(())
}

pub fn finish(id: &str, done: bool) -> Result<()> {
    tell(&json!({ "type": "done", "id": id, "done": done }))
}

pub fn remove(id: &str) -> Result<()> {
    tell(&json!({ "type": "delete", "id": id }))
}

/// Keep a note under another text. Its time stays unless the new text has one,
/// or `timeless` takes it away.
pub fn change(old: &Kept, text: &str, kind: &str, timeless: bool) -> Result<()> {
    let mut request = json!({ "type": "change", "id": old.id, "body": text.trim(), "kind": kind });
    // The old text was read already when it was written.
    if text.trim() != old.body {
        let read = ask("breadpad", &json!({ "type": "read", "text": text }));
        let read = read.context("breadpadd is not running")??;
        if read["time"].is_string() || read["rrule"].is_string() {
            for name in ["body", "time", "rrule"] {
                request[name] = read[name].clone();
            }
        }
    }
    if timeless {
        request["time"] = Value::Null;
        request["rrule"] = Value::Null;
    }
    tell(&request)
}

fn from_reading(answer: &Value) -> Option<Note> {
    let time = answer["time"].as_str().map(DateTime::parse_from_rfc3339);
    Some(Note {
        kind: answer["kind"].as_str()?.to_owned(),
        body: answer["body"].as_str()?.to_owned(),
        time: time.transpose().ok()?.map(|t| t.with_timezone(&Local)),
    })
}

/// Works out what kind of note this is, and when it is for.
pub fn read_note(text: &str) -> Note {
    let said = ask("breadpad", &json!({ "type": "read", "text": text }));
    let read = said.and_then(Result::ok).and_then(|a| from_reading(&a));
    read.unwrap_or_else(|| guess(text, Local::now()))
}

fn guess(text: &str, now: DateTime<Local>) -> Note {
    let words: Vec<&str> = text.split_whitespace().collect();
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let mut used = vec![false; words.len()];
    let (mut day, mut at, mut time) = (None, None, None);
    let mut i = 0;
    while i < words.len() {
        let next = low.get(i + 1).map(String::as_str).unwrap_or("");
        let after = low.get(i + 2).map(String::as_str).unwrap_or("");
        let mut take = 0;
        match low[i].as_str() {
            "in" => {
                let each = match after.trim_end_matches('s') {
                    "second" | "sec" => 1,
                    "minute" | "min" => 60,
                    "hour" => 3600,
                    "day" => 86400,
                    "week" => 604_800,
                    _ => 0,
                };
                if let Some(n) = next
                    .parse::<i64>()
                    .ok()
                    .filter(|n| (1..=10_000).contains(n))
                    && each > 0
                {
                    time = Some(now + TimeDelta::seconds(n * each));
                    take = 3;
                }
            }
            "at" => {
                let spaced = format!("{next}{after}");
                if matches!(after, "am" | "pm") && clock(&spaced).is_some() {
                    at = clock(&spaced);
                    take = 3;
                } else if let Some(t) = clock(next) {
                    at = Some(t);
                    take = 2;
                }
            }
            "today" => (day, take) = (Some(0), 1),
            "tonight" => {
                day = Some(0);
                at = at.or(NaiveTime::from_hms_opt(20, 0, 0));
                take = 1;
            }
            "tomorrow" => (day, take) = (Some(1), 1),
            word => {
                // Only a full name: "sun" and "sat" are ordinary words.
                if word.ends_with("day")
                    && let Ok(wanted) = word.parse::<chrono::Weekday>()
                {
                    let ahead =
                        7 + wanted.num_days_from_monday() - now.weekday().num_days_from_monday();
                    day = Some(u64::from((ahead - 1) % 7 + 1));
                    take = 1;
                    if i > 0 && matches!(low[i - 1].as_str(), "on" | "next") {
                        used[i - 1] = true;
                    }
                }
            }
        }
        for flag in used.iter_mut().skip(i).take(take) {
            *flag = true;
        }
        i += take.max(1);
    }
    if time.is_none() && (day.is_some() || at.is_some()) {
        let clock = at.unwrap_or(NaiveTime::from_hms_opt(7, 0, 0).expect("a real time"));
        let date = now.date_naive() + Days::new(day.unwrap_or(0));
        time = Local.from_local_datetime(&date.and_time(clock)).earliest();
        // "At 7" in the evening means tomorrow.
        if day.is_none() && time.is_some_and(|t| t <= now) {
            time = time.map(|t| t + Days::new(1));
        }
    }
    let kept = words.iter().zip(&used).filter(|(_, used)| !**used);
    let rest: Vec<&str> = kept.map(|(w, _)| *w).collect();
    let body = if rest.is_empty() {
        text.trim().to_owned()
    } else {
        rest.join(" ")
    };
    let start = low.first().map(String::as_str).unwrap_or("");
    let kind = if time.is_some() {
        "reminder"
    } else if text.trim_end().ends_with('?') {
        "question"
    } else if start == "idea:" || text.to_lowercase().starts_with("what if") {
        "idea"
    } else if TASKS.contains(&start) {
        "todo"
    } else {
        "note"
    };
    Note {
        kind: kind.into(),
        body,
        time,
    }
}

/// Adds a note, and a reminder if it has a time. A chosen `kind` wins over what
/// is worked out. Returns what was kept.
pub fn save(text: &str, kind: &str) -> Result<String> {
    let mut request = json!({ "type": "add", "text": text });
    if !kind.is_empty() {
        request["kind"] = kind.into();
    }
    if let Some(answer) = ask("breadpad", &request) {
        let answer = answer?;
        if let Some(why) = answer["warning"].as_str() {
            anyhow::bail!("{why}");
        }
        return Ok(answer["note"]["body"].as_str().unwrap_or(text).to_owned());
    }
    let mut note = guess(text, Local::now());
    if !kind.is_empty() {
        note.kind = kind.to_owned();
    }
    write(&note)?;
    Ok(note.body)
}

fn write(note: &Note) -> Result<()> {
    let dir = data("breadpad");
    fs::create_dir_all(&dir)?;
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let id = format!("{:06x}", (nanos >> 10) & 0xff_ffff);
    let time = note.time.map(|t| t.with_timezone(&Utc));
    let line = json!({
        "id": id, "body": note.body, "type": note.kind, "time": time.map(|t| t.to_rfc3339()),
        "rrule": null, "done": false, "workspace": null, "created": Utc::now().to_rfc3339(),
        "snoozed_until": null, "completed": null, "tags": [], "caldav_uid": null,
    });
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("notes.jsonl"))?;
    // In one write, so that another writer cannot land in the middle.
    file.write_all(format!("{line}\n").as_bytes())?;
    if let Some(time) = note.time {
        let status = Command::new("systemd-run")
            .args(["--user", "--quiet", "--unit"])
            .arg(format!("breadpad-reminder-{id}"))
            .arg("--timer-property")
            .arg(format!("OnCalendar={}", time.format("%Y-%m-%d %H:%M:%S")))
            .args(["--timer-property", "Persistent=true"])
            .args(["--timer-property", "AccuracySec=1s"])
            .args(["--", "breadpad", "fire", &id])
            .status()
            .context("systemd-run")?;
        anyhow::ensure!(status.success(), "the reminder could not be scheduled");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> (String, String, Option<String>) {
        // A Saturday afternoon.
        let now = Local.with_ymd_and_hms(2026, 12, 26, 15, 0, 0).unwrap();
        let n = guess(text, now);
        let time = n.time.map(|t| t.format("%d %H:%M").to_string());
        (n.body, n.kind, time)
    }

    #[test]
    fn the_answer_of_breadclipd_is_read() {
        let answer = json!({ "ok": true, "entries": [
            { "id": 2, "time": 90, "mime": "text/plain", "text": "bread", "image": null, "pinned": true, "new": 1 },
            { "id": 1, "time": 40, "mime": "image/png", "text": null, "image": "/a.png", "pinned": false },
            { "nothing": "known" },
        ]});
        let clips = from_answer(&answer, 100);
        assert_eq!(clips.len(), 2);
        assert_eq!(
            (clips[0].age, clips[0].text.as_str(), clips[0].pinned),
            (10, "bread", true)
        );
        assert_eq!(clips[1].image, Some("/a.png".into()));
    }

    #[test]
    fn the_answer_of_breadpadd_is_read() {
        let answer = json!({ "ok": true, "body": "tea", "kind": "reminder",
            "time": "2026-12-30T09:00:00Z", "rrule": null });
        let note = from_reading(&answer).unwrap();
        assert_eq!(
            (note.kind.as_str(), note.body.as_str()),
            ("reminder", "tea")
        );
        assert_eq!(note.time.unwrap().timestamp(), 1_798_621_200);
        let plain = json!({ "body": "tea", "kind": "note", "time": null });
        assert_eq!(from_reading(&plain).unwrap().time, None);
        assert_eq!(from_reading(&json!({ "ok": true })), None);
    }

    #[test]
    fn kept_notes_are_read_and_put_in_order() {
        let note = |id: &str, time: Value, done: bool, created: &str| {
            json!({ "id": id, "body": id, "type": "todo", "time": time, "rrule": null,
                "done": done, "created": created, "snoozed_until": null, "completed": null })
        };
        let notes = from_notes(&json!({ "notes": [
            note("old", Value::Null, false, "2026-12-01T00:00:00Z"),
            note("new", Value::Null, false, "2026-12-02T00:00:00Z"),
            note("later", json!("2026-12-31T00:00:00Z"), false, "2026-12-01T00:00:00Z"),
            note("soon", json!("2026-12-30T00:00:00Z"), false, "2026-12-01T00:00:00Z"),
            note("finished", json!("2026-12-01T00:00:00Z"), true, "2026-12-01T00:00:00Z"),
            json!({ "id": "from a newer version" }),
        ]}));
        let ids = |which, query| -> Vec<&str> {
            chosen(&notes, which, query)
                .iter()
                .map(|n| n.id.as_str())
                .collect()
        };
        assert_eq!(ids("Open", ""), ["soon", "later", "new", "old"]);
        assert_eq!(ids("Upcoming", ""), ["soon", "later"]);
        assert_eq!(ids("Done", ""), ["finished"]);
        assert_eq!(ids("Open", "LATE"), ["later"]);
    }

    #[test]
    fn a_reminder_that_goes_off_is_read() {
        let mut event = json!({ "event": "due", "at": "2026-12-30T09:00:00Z",
            "note": { "id": "a1", "body": "tea", "rrule": null },
            "snooze": [{ "label": "1 hour", "until": "2026-12-30T10:00:00Z" }] });
        let due = from_due(&event).unwrap();
        assert_eq!(
            (due.id.as_str(), due.body.as_str(), due.repeats),
            ("a1", "tea", false)
        );
        assert_eq!(due.at.timestamp(), 1_798_621_200);
        assert_eq!(
            due.snooze,
            [("1 hour".into(), "2026-12-30T10:00:00Z".into())]
        );
        event["note"]["rrule"] = "RRULE:FREQ=DAILY".into();
        assert!(from_due(&event).unwrap().repeats);
        assert_eq!(from_due(&json!({ "ok": true })), None);
    }

    #[test]
    fn times_are_said_in_few_words() {
        let now = Local.with_ymd_and_hms(2026, 12, 26, 15, 0, 0).unwrap();
        let said = |d: i64| day(now + TimeDelta::days(d), now);
        assert_eq!(said(0), "today at 15:00");
        assert_eq!(said(1), "tomorrow at 15:00");
        assert_eq!(said(-1), "yesterday at 15:00");
        assert_eq!(said(3), "Tuesday at 15:00");
        assert_eq!(said(-9), "17 December at 15:00");
        assert_eq!(said(10), "5 January 2027 at 15:00");
    }

    #[test]
    fn notes_understand_times() {
        let check = |text, body: &str, kind, time: Option<&str>| {
            assert_eq!(
                at(text),
                (body.into(), String::from(kind), time.map(Into::into)),
                "{text}"
            );
        };
        check(
            "pack calculator at 7pm",
            "pack calculator",
            "reminder",
            Some("26 19:00"),
        );
        check("call mum at 9 am", "call mum", "reminder", Some("27 09:00"));
        check("tea in 5 minutes", "tea", "reminder", Some("26 15:05"));
        check(
            "dentist tomorrow at 14:30",
            "dentist",
            "reminder",
            Some("27 14:30"),
        );
        check("bins on monday", "bins", "reminder", Some("28 07:00"));
        check("film on saturday", "film", "reminder", Some("02 07:00"));
        check("buy milk", "buy milk", "todo", None);
        check("why is it slow?", "why is it slow?", "question", None);
        check("meet at the park", "meet at the park", "note", None);
        check("sit in 2 chairs", "sit in 2 chairs", "note", None);
        check("sun hat", "sun hat", "note", None);
        check("at 25:00", "at 25:00", "note", None);
        check("tomorrow", "tomorrow", "reminder", Some("27 07:00"));
    }
}
