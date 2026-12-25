//! Automations: breadd's rules in plain words.

use anyhow::Result;
use chrono::{DateTime, Local};
use serde_json::json;

use super::{HostOf, Shell, item, list, short};
use crate::{
    Item, Message,
    breadd::{self, Rule, Rules},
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

const DEEDS: [(&str, &str, &str); 5] = [
    (
        "exec",
        "wpctl set-mute @DEFAULT_AUDIO_SINK@ 1",
        "mute the sound",
    ),
    ("exec", "brightnessctl set 40%", "dim the screen to 40%"),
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
                            let why = format!("Because {}", when(&r.on));
                            out.push((capital(&deed(r)), why, at.unwrap_or_default()));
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
        Rule {
            on,
            kind,
            what,
            off: false,
        }
    }

    pub(super) fn fill_auto(&mut self) {
        let sentence = |r: &Rule| format!("When {}, {}", when(&r.on), deed(r));
        let rules = self.auto.rules.iter().enumerate().map(|(i, r)| Item {
            on: !r.off,
            ..item(i.to_string(), "bolt", &sentence(r))
        });
        self.panel.set_rules(list(rules.collect()));
        let past = self.auto.past.iter().map(|(what, why, at)| Item {
            note: why.as_str().into(),
            end: at.as_str().into(),
            ..item("", "bolt", what)
        });
        self.panel.set_past(list(past.collect()));
        self.panel
            .set_auto_trouble(self.auto.trouble.as_str().into());
        let choice = |verb: &str, i: usize, chosen: usize, words: &str| Item {
            on: i == chosen,
            ..item(format!("{verb}:{i}"), "", &capital(words))
        };
        let events = EVENTS.iter().enumerate();
        let events = events.map(|(i, (_, words))| choice("auto-on", i, self.auto.on, words));
        self.panel.set_events(list(events.collect()));
        let scenes = self.scenes.iter().map(|s| format!("open {}", s.name));
        let deeds = DEEDS
            .iter()
            .map(|(_, _, words)| (*words).to_owned())
            .chain(scenes);
        let deeds = deeds.enumerate();
        let deeds = deeds.map(|(i, words)| choice("auto-do", i, self.auto.deed, &words));
        self.panel.set_deeds(list(deeds.collect()));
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
            _ => (capital(&deed(rule)), "You tried this automation"),
        };
        self.say(host, notice(&title, body));
    }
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
}
