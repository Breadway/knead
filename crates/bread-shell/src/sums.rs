//! Sums typed in the search, worked out by breadcalc's own engine.

use std::{
    fs,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use breadcalc_engine::{Angle, Function, Num, Session, set_rates};
use serde_json::Value;

/// It is worked out again with every letter.
const LIMIT: Duration = Duration::from_millis(40);

/// A file of breadcalc's, and when it was last changed.
struct File {
    path: Option<PathBuf>,
    seen: Option<SystemTime>,
}

impl File {
    fn new(variable: &str, home: &str, name: &str) -> Self {
        let absolute = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let base = absolute(variable).or_else(|| Some(absolute("HOME")?.join(home)));
        Self {
            path: base.map(|b| b.join("breadcalc").join(name)),
            seen: None,
        }
    }

    /// What is in it, if that is new.
    fn news(&mut self) -> Option<Value> {
        let path = self.path.as_ref()?;
        let changed = fs::metadata(path).ok()?.modified().ok();
        if changed == self.seen {
            return None;
        }
        self.seen = changed;
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }
}

struct Sums {
    session: Session,
    state: File,
    rates: File,
}

static SUMS: Mutex<Option<Sums>> = Mutex::new(None);

/// The names, functions and angles of the calculator, so both say the same.
fn session(all: &Value) -> Session {
    let mut session = Session {
        limit: LIMIT,
        ..Session::default()
    };
    session.angle = match all["angle"].as_u64() {
        Some(1) => Angle::Radians,
        Some(2) => Angle::Gradians,
        _ => Angle::Degrees,
    };
    for (name, value) in all["values"].as_object().into_iter().flatten() {
        if let Some(value) = value.as_str().and_then(Num::load) {
            session.values.insert(name.clone(), value);
        }
    }
    for one in all["functions"].as_array().into_iter().flatten() {
        let inputs = one[1].as_array().into_iter().flatten();
        let inputs = inputs.filter_map(|i| Some(i.as_str()?.to_owned()));
        if let (Some(name), Some(text)) = (one[0].as_str(), one[2].as_str()) {
            let function = Function {
                inputs: inputs.collect(),
                text: text.into(),
            };
            session.functions.insert(name.into(), function);
        }
    }
    session
}

/// Whether it could be more than the name of something.
fn may_be_a_sum(text: &str) -> bool {
    text.len() <= 200
        && text.chars().any(|c| c.is_ascii_digit())
        && text
            .chars()
            .skip(1)
            .any(|c| c == ' ' || "+-*/^%!(×÷−√".contains(c))
}

fn work_out(session: &Session, text: &str) -> Option<(String, String)> {
    let text = text.trim();
    if !may_be_a_sum(text) {
        return None;
    }
    let answer = session.preview(text).ok().filter(|a| a.named.is_empty())?;
    let plain = answer.text.replace('\u{2212}', "-");
    if plain == text {
        return None;
    }
    let shown = if answer.unit.is_empty() {
        answer.text
    } else {
        format!("{} {}", answer.text, answer.unit)
    };
    Some((shown, plain))
}

/// The answer as it is shown, and as it is copied.
pub fn answer(text: &str) -> Option<(String, String)> {
    let mut sums = SUMS.lock().unwrap_or_else(PoisonError::into_inner);
    let sums = sums.get_or_insert_with(|| Sums {
        session: session(&Value::Null),
        state: File::new("XDG_STATE_HOME", ".local/state", "state.json"),
        rates: File::new("XDG_CACHE_HOME", ".cache", "rates.json"),
    });
    if !may_be_a_sum(text.trim()) {
        return None;
    }
    if let Some(all) = sums.state.news() {
        sums.session = session(&all);
    }
    if let Some(all) = sums.rates.news() {
        let rates = all["rates"].as_array().into_iter().flatten();
        set_rates(rates.filter_map(|r| Some((r[0].as_str()?, r[1].as_str()?, r[2].as_str()?))));
    }
    work_out(&sums.session, text)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn said(text: &str) -> Option<String> {
        work_out(&session(&Value::Null), text).map(|(shown, _)| shown)
    }

    #[test]
    fn sums() {
        for (text, answer) in [
            ("24*7", "168"),
            ("1 + 2 * 3", "7"),
            ("0.1+0.2", "0.3"),
            ("1,000 / 8", "125"),
            ("200 + 10%", "220"),
            ("sqrt(16)", "4"),
            ("5 ft 3 in to cm", "160.02 cm"),
        ] {
            assert_eq!(said(text).as_deref(), Some(answer), "{text}");
        }
        for text in [
            "42",
            "-5",
            "1/0",
            "2+",
            "a+1",
            "3-",
            "firefox 2",
            "4k",
            "mp3 player",
            "x = 3",
        ] {
            assert_eq!(said(text), None, "{text}");
        }
    }

    #[test]
    fn what_is_copied_can_be_pasted_anywhere() {
        let (shown, copied) = work_out(&session(&Value::Null), "3 - 5").unwrap();
        assert_eq!((shown.as_str(), copied.as_str()), ("\u{2212}2", "-2"));
    }

    #[test]
    fn typing_is_never_held_up() {
        let long = format!("1+{}1", "-".repeat(190));
        let deep = "(".repeat(199) + "1";
        for text in [
            "9^9^9^9",
            "99999999!",
            "2^99999999",
            "fib 99999999",
            &long,
            &deep,
        ] {
            let begun = Instant::now();
            let _ = said(text);
            assert!(
                begun.elapsed() < Duration::from_millis(400),
                "{text}: {:?}",
                begun.elapsed()
            );
        }
    }

    #[test]
    fn the_calculators_own_names_are_known() {
        let all = serde_json::json!({ "angle": 1, "functions": [["twice", ["x"], "2 * x"]] });
        let (shown, _) = work_out(&session(&all), "twice(21)").unwrap();
        assert_eq!(shown, "42");
    }
}
