//! Automations: breadd's rules in plain words.

use anyhow::Result;
use chrono::{DateTime, Local};
use serde_json::json;

use super::{HostOf, Shell, item, renew, short};
use crate::{
    Item, Message,
    breadd::{self, Rule, Rules},
    habits::Habits,
    knead,
    notices::Notice,
};

/// Event, how it reads after "When", and how it reads alone.
const EVENTS: [(&str, &str); 9] = [
    ("device.dock.connected", "the dock connects"),
    ("device.dock.disconnected", "the dock is unplugged"),
    ("power.ac.connected", "the charger is plugged in"),
    ("power.ac.disconnected", "the charger is unplugged"),
    ("power.battery.low", "the battery runs low"),
    ("network.connected", "the network connects"),
    ("crumbs.profile.changed", "the Wi-Fi profile changes"),
    ("shot.captured", "you take a screenshot"),
    ("lock.unlocked", "you unlock the screen"),
];

/// A test for the shell, and how it reads after "and". breadd's rules have no
/// conditions, so the command makes the test itself.
const CONDITIONS: [(&str, &str); 3] = [
    ("[ $(date +%-H) -ge 18 ]", "it is after 18:00"),
    (
        "[ $(cat /sys/class/power_supply/BAT*/capacity | head -n1) -lt 50 ]",
        "the battery is under 50%",
    ),
    (
        "! grep -qx 1 /sys/class/power_supply/A*/online",
        "the charger is out",
    ),
];

const DEEDS: [(&str, &str, &str); 5] = [
    (
        "exec",
        "wpctl set-mute @DEFAULT_AUDIO_SINK@ 1",
        "mute the sound",
    ),
    (
        "exec",
        "brightnessctl --save set 40%",
        "dim the screen to 40%",
    ),
    (
        "exec",
        "brightnessctl set 100%",
        "brighten the screen fully",
    ),
    ("exec", "loginctl lock-session", "lock the screen"),
    ("notify", "An automation ran", "tell you about it"),
];

#[derive(Default)]
pub struct Automations {
    rules: Vec<Rule>,
    past: Vec<(String, String, String)>,
    trouble: String,
    on: usize,
    deed: usize,
    /// 0 for always, or one more than a condition's place.
    only: usize,
    pub habits: Habits,
    /// What was last offered, if it has not been answered.
    offer: Option<Rule>,
}

/// Take a rule's condition off, if it is one of ours.
fn bare(rule: &Rule) -> (Rule, Option<usize>) {
    for (i, (test, _)) in CONDITIONS.iter().enumerate() {
        let start = format!("if {test}; then ");
        let inside = rule.what.strip_prefix(&start);
        if let Some(what) = inside.and_then(|w| w.strip_suffix("; fi")) {
            let told = what
                .strip_prefix("notify-send '")
                .and_then(|w| w.strip_suffix('\''));
            let mut bare = rule.clone();
            match told {
                Some(words) => (bare.kind, bare.what) = ("notify".into(), words.to_owned()),
                None => what.clone_into(&mut bare.what),
            }
            return (bare, Some(i));
        }
    }
    (rule.clone(), None)
}

fn only_if(rule: &mut Rule, condition: usize) {
    let what = match rule.kind.as_str() {
        "notify" => format!("notify-send '{}'", rule.what),
        _ => std::mem::take(&mut rule.what),
    };
    rule.kind = "exec".into();
    rule.what = format!("if {}; then {what}; fi", CONDITIONS[condition].0);
}

/// The command that takes back what a rule did.
fn undo(rule: &Rule) -> Option<String> {
    let (rule, _) = bare(rule);
    if rule.what == DEEDS[0].1 {
        return Some("wpctl set-mute @DEFAULT_AUDIO_SINK@ 0".into());
    }
    (rule.what == DEEDS[1].1).then(|| "brightnessctl --restore".into())
}

fn sentence(rule: &Rule) -> String {
    let (inner, condition) = bare(rule);
    let only = condition.map_or(String::new(), |i| format!(" and {}", CONDITIONS[i].1));
    format!("When {}{only}, {}", when(&rule.on), deed(&inner))
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

fn when(on: &str) -> String {
    let known = EVENTS.iter().find(|(event, _)| *event == on);
    known.map_or_else(
        || format!("bread.{on} happens"),
        |(_, words)| (*words).to_owned(),
    )
}

fn scene_command(name: &str) -> String {
    let ask = json!({ "request": "do", "action": "scene", "open": name }).to_string();
    format!("knead msg '{}'", ask.replace('\'', "'\\''"))
}

fn deed(rule: &Rule) -> String {
    let known = DEEDS
        .iter()
        .find(|(kind, what, _)| (*kind, *what) == (rule.kind.as_str(), rule.what.as_str()));
    if let Some((_, _, words)) = known {
        return (*words).to_owned();
    }
    let scene = || {
        let ask = rule.what.strip_prefix("knead msg '")?.strip_suffix('\'')?;
        let ask: serde_json::Value = serde_json::from_str(&ask.replace("'\\''", "'")).ok()?;
        (ask["action"] == "scene").then(|| ask["open"].as_str().map(|n| format!("open {n}")))?
    };
    match rule.kind.as_str() {
        "notify" => format!("say \u{201c}{}\u{201d}", rule.what),
        "" => "do nothing, because it is not finished".to_owned(),
        _ => scene().unwrap_or_else(|| format!("run {}", short(&rule.what, 60))),
    }
}

impl Shell {
    pub(super) fn open_automations(&mut self) {
        self.auto.trouble.clear();
        self.load_rules();
    }

    fn load_rules(&mut self) {
        match Rules::load() {
            Ok(rules) => self.auto.rules = rules.all(),
            Err(error) => {
                self.auto.rules.clear();
                self.auto.trouble = format!("{error:#}");
            }
        }
    }

    /// Ask breadd what has happened, and work out which rules that set off.
    pub(super) fn read_past(&mut self) {
        self.auto.past.clear();
        let rules: Vec<Rule> = self.auto.rules.iter().filter(|r| !r.off).cloned().collect();
        self.to.job(move || {
            let found = breadd::past().map(|all| {
                let mut out = Vec::new();
                for h in all {
                    for r in &rules {
                        if breadd::matches(&format!("bread.{}", r.on), &h.event) {
                            let at = DateTime::from_timestamp_millis(h.at as i64);
                            let at =
                                at.map(|t| t.with_timezone(&Local).format("%H:%M").to_string());
                            let (inner, only) = bare(r);
                            // It may not have been true at the time.
                            let only = only.map_or(String::new(), |i| {
                                format!(", only if {}", CONDITIONS[i].1)
                            });
                            let why = format!("Because {}{only}", when(&r.on));
                            out.push((capital(&deed(&inner)), why, at.unwrap_or_default()));
                        }
                    }
                }
                out.truncate(12);
                out
            });
            Message::Past(found.map_err(|e| format!("{e:#}")))
        });
    }

    pub(super) fn past(
        &mut self,
        host: &mut HostOf,
        found: Result<Vec<(String, String, String)>, String>,
    ) {
        match found {
            Ok(past) => self.auto.past = past,
            Err(why) => self.auto.trouble = capital(&why),
        }
        if self.view == "log" {
            self.refresh(host);
        }
    }

    fn building(&self) -> Rule {
        let on = EVENTS[self.auto.on % EVENTS.len()].0.to_owned();
        let (kind, what) = match DEEDS.get(self.auto.deed) {
            Some((kind, what, _)) => ((*kind).to_owned(), (*what).to_owned()),
            None => {
                let scene = self.scenes.get(self.auto.deed - DEEDS.len());
                let name = scene.map_or("", |s| s.name.as_str());
                ("exec".to_owned(), scene_command(name))
            }
        };
        let mut rule = Rule {
            on,
            kind,
            what,
            off: false,
        };
        if let Some(condition) = self.auto.only.checked_sub(1) {
            only_if(&mut rule, condition % CONDITIONS.len());
        }
        rule
    }

    pub(super) fn fill_auto(&mut self) {
        let rules = self.auto.rules.iter().enumerate().map(|(i, r)| Item {
            on: !r.off,
            ..item(i.to_string(), "bolt", &sentence(r))
        });
        self.panel
            .set_rules(renew(self.panel.get_rules(), rules.collect()));
        let past = self.auto.past.iter().map(|(what, why, at)| Item {
            note: why.as_str().into(),
            end: at.as_str().into(),
            ..item("", "bolt", what)
        });
        self.panel
            .set_past(renew(self.panel.get_past(), past.collect()));
        self.panel
            .set_auto_trouble(self.auto.trouble.as_str().into());
        let choice = |verb: &str, i: usize, chosen: usize, words: &str| Item {
            on: i == chosen,
            ..item(format!("{verb}:{i}"), "", &capital(words))
        };
        let events = EVENTS.iter().enumerate();
        let events = events.map(|(i, (_, words))| choice("auto-on", i, self.auto.on, words));
        self.panel
            .set_events(renew(self.panel.get_events(), events.collect()));
        let only = CONDITIONS.iter().map(|(_, words)| *words);
        let only = std::iter::once("any time").chain(only).enumerate();
        let only = only.map(|(i, words)| choice("auto-if", i, self.auto.only, words));
        self.panel
            .set_conditions(renew(self.panel.get_conditions(), only.collect()));
        self.panel.set_learning(self.auto.habits.on());
        let scenes = self.scenes.iter().map(|s| format!("open {}", s.name));
        let deeds = DEEDS
            .iter()
            .map(|(_, _, words)| (*words).to_owned())
            .chain(scenes);
        let deeds = deeds.enumerate();
        let deeds = deeds.map(|(i, words)| choice("auto-do", i, self.auto.deed, &words));
        self.panel
            .set_deeds(renew(self.panel.get_deeds(), deeds.collect()));
        let new = self.building();
        self.panel
            .set_sentence(format!("{}.", sentence(&new)).into());
        self.panel
            .set_code(format!("[[rule]]\non = {:?}\n{} = {:?}", new.on, new.kind, new.what).into());
    }

    pub(super) fn auto_act(&mut self, host: &mut HostOf, verb: &str, rest: &str) {
        let n = rest.parse::<usize>();
        self.auto.trouble.clear();
        match verb {
            "auto-on" => self.auto.on = n.unwrap_or(0),
            "auto-do" => self.auto.deed = n.unwrap_or(0),
            "auto-if" => self.auto.only = n.unwrap_or(0),
            "auto-learn" => self.auto.habits.flip(),
            "auto-try" => {
                let rule = match n {
                    Ok(n) => self.auto.rules.get(n).cloned(),
                    Err(_) => Some(self.building()),
                };
                if let Some(rule) = rule {
                    self.close(host);
                    self.try_rule(host, &rule);
                }
                return;
            }
            _ => {
                let new = self.building();
                let changed = Rules::load().and_then(|mut rules| {
                    match (verb, n) {
                        ("auto-flip", Ok(n)) => rules.flip(n)?,
                        ("auto-remove", Ok(n)) => rules.remove(n)?,
                        ("auto-save", _) => rules.add(&new)?,
                        _ => {}
                    }
                    rules.save()
                });
                if let Err(error) = changed {
                    self.auto.trouble = format!("{error:#}");
                }
                self.load_rules();
                if verb == "auto-save" {
                    let anchor = Some(self.anchor);
                    return self.open(host, "auto", anchor);
                }
            }
        }
        self.refresh(host);
    }

    fn try_rule(&mut self, host: &mut HostOf, rule: &Rule) {
        if rule.kind != "notify" {
            // Through Knead, which refuses what would reach past its window.
            let ask = json!({ "request": "do", "action": "exec", "command": rule.what });
            if let Err(error) = knead::ask(&ask) {
                return self.say(host, notice("That did not work", &error.to_string()));
            }
        }
        let (title, body) = match rule.kind.as_str() {
            "notify" => (rule.what.clone(), "You tried this automation"),
            _ => (capital(&deed(&bare(rule).0)), "You tried this automation"),
        };
        let mut said = notice(&title, body);
        said.actions = undo(rule).map(undo_button).into_iter().collect();
        self.say(host, said);
    }

    // What breadd sees

    /// Say which rules this sets off, and remember it for suggestions.
    pub(super) fn happened(&mut self, event: &str) {
        let on = event.strip_prefix("bread.").unwrap_or(event);
        if EVENTS.iter().any(|(known, _)| *known == on) {
            self.auto.habits.happened(on);
        }
        let (to, event) = (self.to.clone(), event.to_owned());
        std::thread::spawn(move || {
            let rules = Rules::load().map(|r| r.all()).unwrap_or_default();
            for rule in rules {
                let hit = !rule.off && breadd::matches(&format!("bread.{}", rule.on), &event);
                let (inner, condition) = bare(&rule);
                // breadd shows a notification of its own for those.
                if !hit || inner.kind == "notify" {
                    continue;
                }
                let holds = condition.is_none_or(|i| {
                    let test = ["-c", CONDITIONS[i].0];
                    let test = std::process::Command::new("sh").args(test).status();
                    test.is_ok_and(|s| s.success())
                });
                if holds {
                    let why = format!("Because {}", when(&rule.on));
                    let done = Message::Ran(capital(&deed(&inner)), why, undo(&rule));
                    let _ = to.send(done);
                }
            }
        });
    }

    pub(super) fn ran(&mut self, host: &mut HostOf, what: &str, why: &str, undo: Option<String>) {
        let mut said = notice(what, why);
        said.actions = vec![("why".into(), "Why?".into())];
        said.actions.extend(undo.map(undo_button));
        self.say(host, said);
    }

    /// The user did this by hand. If it is a habit, offer to do it for them.
    pub(super) fn did(&mut self, host: &mut HostOf, what: &str) {
        let Some(on) = self.auto.habits.did(what) else {
            return;
        };
        let rule = Rule {
            on,
            kind: "exec".into(),
            what: what.to_owned(),
            off: false,
        };
        let known = Rules::load().map(|r| r.all()).unwrap_or_default();
        if known
            .iter()
            .any(|r| r.on == rule.on && bare(r).0.what == rule.what)
        {
            return;
        }
        let body = format!(
            "Twice now, after {}, you chose to {}.",
            when(&rule.on),
            deed(&rule)
        );
        let mut said = notice("Do this every time?", &body);
        said.timeout = 15_000;
        said.actions = [
            ("automate", "Automate it"),
            ("later", "Not now"),
            ("never", "Never"),
        ]
        .map(|(key, label)| (key.into(), label.into()))
        .to_vec();
        self.auto.offer = Some(rule);
        self.say(host, said);
    }

    pub(super) fn did_scene(&mut self, host: &mut HostOf, name: &str) {
        self.did(host, &scene_command(name));
    }

    pub(super) fn did_mute(&mut self, host: &mut HostOf) {
        self.did(host, DEEDS[0].1);
    }

    /// Answer an offer.
    pub(super) fn answer(&mut self, host: &mut HostOf, yes: bool) {
        let Some(rule) = self.auto.offer.take() else {
            return;
        };
        if !yes {
            return self.auto.habits.never(&rule.on, &rule.what);
        }
        let added = Rules::load().and_then(|mut rules| {
            rules.add(&rule)?;
            rules.save()
        });
        let said = match added {
            Ok(()) => notice("Automation added", &format!("{}.", sentence(&rule))),
            Err(error) => notice("Not added", &format!("{error:#}")),
        };
        self.say(host, said);
    }
}

fn undo_button(command: String) -> (String, String) {
    (format!("undo:{command}"), "Undo".into())
}

fn notice(title: &str, body: &str) -> Notice {
    Notice {
        app: "Automations".into(),
        title: title.into(),
        body: body.into(),
        passing: true,
        ..Notice::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_read_as_sentences() {
        let rule = |kind: &str, what: &str| Rule {
            kind: kind.into(),
            what: what.into(),
            ..Rule::default()
        };
        assert_eq!(deed(&rule("exec", DEEDS[0].1)), "mute the sound");
        assert_eq!(
            deed(&rule("exec", &scene_command("Bob's desk"))),
            "open Bob's desk"
        );
        assert_eq!(deed(&rule("run", "~/dock.sh")), "run ~/dock.sh");
        assert_eq!(when("device.dock.connected"), "the dock connects");
        assert_eq!(when("foo.bar"), "bread.foo.bar happens");
    }

    #[test]
    fn conditions_can_be_put_on_and_taken_off() {
        for (kind, what, _) in DEEDS {
            for i in 0..CONDITIONS.len() {
                let plain = Rule {
                    kind: kind.into(),
                    what: what.into(),
                    ..Rule::default()
                };
                let mut rule = plain.clone();
                only_if(&mut rule, i);
                assert_eq!(bare(&rule), (plain, Some(i)));
            }
        }
    }

    #[test]
    fn conditions_are_sound_shell() {
        for (test, _) in CONDITIONS {
            let command = format!("if {test}; then :; fi");
            let checked = std::process::Command::new("sh")
                .args(["-n", "-c", &command])
                .status();
            assert!(checked.unwrap().success(), "{test}");
        }
    }
}
