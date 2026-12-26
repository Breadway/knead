//! Choosing what an app may see.

use std::{io::Write, os::unix::net::UnixStream};

use slint::Image;

use super::{HostOf, Shell, list, shot::shown};
use crate::{Choice, Message, pick};

const ACROSS: usize = 3;

#[derive(Default)]
pub struct Share {
    cards: Vec<(pick::Card, Image)>,
    selected: usize,
    /// Whoever asked. Dropping it says no.
    asker: Option<UnixStream>,
}

impl Share {
    fn screens(&self) -> usize {
        let screen = |c: &&(pick::Card, Image)| c.0.answer.starts_with("screen:");
        self.cards.iter().filter(screen).count()
    }
}

/// Where an arrow key leads, with `first` cards in rows of their own.
fn step(at: usize, key: &str, first: usize, all: usize) -> usize {
    let mut rows = Vec::new();
    for (from, to) in [(0, first), (first, all)] {
        let starts = (from..to).step_by(ACROSS);
        rows.extend(starts.map(|s| s..(s + ACROSS).min(to)));
    }
    let Some(row) = rows.iter().position(|r| r.contains(&at)) else {
        return 0;
    };
    let column = at - rows[row].start;
    let to = match key {
        "left" => return at.saturating_sub(1),
        "right" => return (at + 1).min(all - 1),
        "up" => row.saturating_sub(1),
        _ => (row + 1).min(rows.len() - 1),
    };
    (rows[to].start + column).min(rows[to].end - 1)
}

impl Shell {
    pub(super) fn asked_to_share(&mut self, path: String) {
        self.to
            .job(move || Message::Offered(pick::fetch(&path).map_err(|e| e.to_string())));
    }

    pub(super) fn offered(
        &mut self,
        host: &mut HostOf,
        offer: Result<(Vec<pick::Card>, UnixStream), String>,
    ) {
        let (cards, asker) = match offer {
            Ok(offer) => offer,
            Err(error) => return tracing::warn!("share: {error}"),
        };
        if self.view == "share" {
            self.close(host);
        }
        let with_picture = |card: pick::Card| {
            let picture = card.picture.as_ref().map(shown).unwrap_or_default();
            (card, picture)
        };
        self.share = Share {
            cards: cards.into_iter().map(with_picture).collect(),
            selected: 0,
            asker: Some(asker),
        };
        self.open(host, "share", None);
    }

    pub(super) fn fill_share(&mut self) {
        let first = self.share.screens();
        let mut choices = Vec::new();
        for n in 0..self.share.cards.len() {
            let (card, picture) = &self.share.cards[n];
            let (app, name, picture) = (card.app.clone(), card.name.clone(), picture.clone());
            choices.push(Choice {
                number: n as i32,
                name: name.into(),
                icon: if app.is_empty() {
                    Image::default()
                } else {
                    self.icon_of(&app)
                },
                picture,
            });
        }
        let windows = choices.split_off(first);
        self.panel.set_share_screens(list(choices));
        self.panel.set_share_windows(list(windows));
        self.panel.set_share_selected(self.share.selected as i32);
    }

    /// An arrow key, or the number of what was clicked, or nothing for Enter.
    pub(super) fn share_key(&mut self, host: &mut HostOf, what: &str) {
        let all = self.share.cards.len();
        if all == 0 {
            return;
        }
        if ["left", "right", "up", "down"].contains(&what) {
            self.share.selected = step(self.share.selected, what, self.share.screens(), all);
            self.panel.set_share_selected(self.share.selected as i32);
            return;
        }
        let chosen = what.parse().unwrap_or(self.share.selected);
        if let (Some((card, _)), Some(asker)) =
            (self.share.cards.get(chosen), &mut self.share.asker)
            && let Err(error) = writeln!(asker, "{}", card.answer)
        {
            tracing::warn!("share: {error}");
        }
        self.close(host);
    }

    pub(super) fn end_share(&mut self) {
        self.share = Share::default();
        self.panel.set_share_screens(list(Vec::new()));
        self.panel.set_share_windows(list(Vec::new()));
    }
}

#[cfg(test)]
mod tests {
    use super::step;

    #[test]
    fn arrows_move_between_screens_and_windows() {
        // Two screens above five windows: 0 1 / 2 3 4 / 5 6
        let go = |at, key| step(at, key, 2, 7);
        assert_eq!((go(0, "down"), go(1, "down"), go(4, "up")), (2, 3, 1));
        assert_eq!((go(4, "down"), go(6, "down"), go(6, "right")), (6, 6, 6));
        assert_eq!((go(0, "left"), go(0, "up"), go(1, "right")), (0, 0, 2));
        assert_eq!(step(0, "down", 0, 1), 0);
    }
}
