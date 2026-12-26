//! Moving windows and whole workspaces from one monitor to another.

use super::{Rect, Stack, Win, WindowId, Workspace, World};

/// A workspace on its way to another monitor, with its windows.
#[derive(Debug)]
pub struct Space {
    workspace: Workspace,
    windows: Vec<(WindowId, Win)>,
    stacks: Vec<Stack>,
    /// It was the one being shown.
    shown: bool,
    /// The space its windows were laid out in.
    area: Rect,
}

/// Everything a monitor had when it was unplugged.
#[derive(Debug, Default)]
pub struct Luggage {
    spaces: Vec<Space>,
    shelf: Vec<(WindowId, Win)>,
}

impl World {
    fn pack(&mut self, index: usize) -> Space {
        let workspace = self.workspaces.remove(index);
        let ids = &workspace.history;
        let windows = ids.iter().filter_map(|id| self.windows.remove_entry(id));
        let windows = windows.collect();
        let ours = |s: &mut Stack| ids.contains(&s.active);
        let stacks = self.stacks.extract_if(.., ours).collect();
        self.last = self.last.filter(|id| !ids.contains(id));
        let shown = index == self.active;
        if index < self.active {
            self.active -= 1;
        }
        Space {
            windows,
            stacks,
            shown,
            area: self.area(),
            workspace,
        }
    }

    /// Put things in order after workspaces have come or gone.
    fn repacked(&mut self) {
        if self.workspaces.last().is_none_or(|w| !self.is_blank(w)) {
            self.workspaces.push(Workspace::new(self.next_workspace));
            self.next_workspace += 1;
        }
        self.active = self.active.min(self.workspaces.len() - 1);
        self.view.snap(self.active as f64);
        self.order_places();
        self.relayout();
        self.tidy();
    }

    /// This monitor is going away: hand over everything on it.
    pub fn pack_all(&mut self) -> Luggage {
        self.drag_end();
        self.set_overview(false);
        self.swipe = None;
        self.closing.clear();
        while let Some((id, _)) = self.pips.last() {
            self.bring_back(*id);
        }
        let mut spaces = Vec::new();
        for index in (0..self.workspaces.len()).rev() {
            if !self.is_spare(&self.workspaces[index]) {
                spaces.push(self.pack(index));
            }
        }
        spaces.reverse();
        let shelf = std::mem::take(&mut self.shelf);
        let shelf = shelf.iter().filter_map(|id| self.windows.remove_entry(id));
        let shelf = shelf.collect();
        self.repacked();
        Luggage { spaces, shelf }
    }

    /// Take in another monitor's workspaces, after our own. `home` is the
    /// monitor they go back to.
    pub fn unpack(&mut self, luggage: Luggage, home: Option<&str>) {
        self.drag_end();
        let area = self.area();
        for mut space in luggage.spaces {
            let end = self.workspaces.len();
            let index = match self.workspaces.last() {
                Some(last) if self.is_blank(last) => end - 1,
                _ => end,
            };
            let id = self.next_workspace;
            self.next_workspace += 1;
            space.workspace.id = id;
            space.workspace.home = home.map(str::to_owned);
            space.workspace.was_shown = space.shown;
            for (window, mut win) in space.windows {
                win.workspace = id;
                win.float = win.float.map(|r| refit(r, space.area, area));
                self.windows.insert(window, win);
            }
            self.stacks.append(&mut space.stacks);
            self.workspaces.insert(index, space.workspace);
            if index <= self.active {
                self.active += 1;
            }
        }
        for (id, win) in luggage.shelf {
            self.windows.insert(id, win);
            self.shelf.push(id);
        }
        self.repacked();
    }

    /// A monitor is back: hand over the workspaces that came from it.
    pub fn pack_for(&mut self, home: &str) -> Luggage {
        self.drag_end();
        self.set_overview(false);
        let mut spaces = Vec::new();
        for index in (0..self.workspaces.len()).rev() {
            if self.workspaces[index].home.as_deref() == Some(home) {
                let mut space = self.pack(index);
                space.shown = space.workspace.was_shown;
                spaces.push(space);
            }
        }
        spaces.reverse();
        self.repacked();
        Luggage {
            spaces,
            shelf: Vec::new(),
        }
    }

    /// Settle in on a monitor that was just plugged in, showing the workspace
    /// that was being shown when it left.
    pub fn move_in(&mut self, luggage: Luggage) {
        self.unpack(luggage, None);
        if let Some(index) = self.workspaces.iter().position(|w| w.was_shown) {
            self.active = index;
        }
        for w in &mut self.workspaces {
            w.was_shown = false;
        }
        self.repacked();
    }

    /// Take a window, with any stacked with it, off this monitor.
    pub fn send_away(&mut self, id: WindowId) -> Option<Luggage> {
        self.drag_end();
        self.windows.get(&id)?;
        if self.shelf.contains(&id) || self.is_pip(id) {
            self.bring_back(id);
        }
        let to = self.workspaces.len();
        self.workspaces.push(Workspace::new(self.next_workspace));
        self.next_workspace += 1;
        let members = self.members(id);
        self.send_only(&members, id, to);
        let space = self.pack(to);
        self.repacked();
        Some(Luggage {
            spaces: vec![space],
            shelf: Vec::new(),
        })
    }

    /// Put windows sent from another monitor on the workspace shown here.
    pub fn receive(&mut self, luggage: Luggage) {
        let ids: Vec<WindowId> = luggage
            .spaces
            .iter()
            .filter_map(|s| s.workspace.focused())
            .collect();
        self.set_overview(false);
        let here = self.workspaces[self.active].id;
        self.unpack(luggage, None);
        for id in ids {
            let to = self.index_of(here);
            let members = self.members(id);
            self.send_only(&members, id, to);
            self.focus(id);
        }
        self.repacked();
    }
}

/// The same place on a screen of another size.
fn refit(r: Rect, from: Rect, to: Rect) -> Rect {
    let (w, h) = (r.w.min(to.w), r.h.min(to.h));
    let along = |at: f64, room: f64| if room > 0.0 { at / room } else { 0.5 };
    let across = along(r.x - from.x, from.w - r.w).clamp(0.0, 1.0);
    let down = along(r.y - from.y, from.h - r.h).clamp(0.0, 1.0);
    Rect::new(to.x + across * (to.w - w), to.y + down * (to.h - h), w, h).rounded()
}

#[cfg(test)]
mod tests {
    use super::super::{Action, Look, WorkspaceRef};
    use super::*;

    const IDS: [WindowId; 4] = [WindowId(1), WindowId(2), WindowId(3), WindowId(4)];

    fn world(w: f64, h: f64, ids: &[WindowId]) -> World {
        let mut world = World::new(Rect::new(0.0, 0.0, w, h), Look::default());
        for id in ids {
            world.open(*id, None, None);
        }
        settle(&mut world);
        world
    }

    fn settle(w: &mut World) {
        for _ in 0..600 {
            if !w.step(1.0 / 60.0) {
                return;
            }
        }
        panic!("animations never settled");
    }

    fn act(w: &mut World, action: Action) {
        w.apply(&action).unwrap();
        settle(w);
    }

    fn numbers(w: &World) -> Vec<Vec<u64>> {
        let ids = |s: &super::super::WorkspaceState| s.windows.iter().map(|w| w.id.0).collect();
        w.state().iter().map(ids).collect()
    }

    fn inside(w: &World) {
        for space in w.state() {
            for window in space.windows {
                let (r, s) = (window.rect, w.screen);
                assert!(r.x >= 0.0 && r.y >= 0.0, "{r:?}");
                assert!(r.x + r.w <= s.w && r.y + r.h <= s.h, "{r:?}");
            }
        }
    }

    #[test]
    fn unplugging_moves_workspaces_and_plugging_in_returns_them() {
        let mut laptop = world(1920.0, 1200.0, &IDS[..1]);
        let mut big = world(3840.0, 2160.0, &IDS[1..3]);
        let away = Action::Move {
            workspace: WorkspaceRef::Number(2),
        };
        act(&mut big, away);
        act(&mut big, Action::Float);
        let before = (numbers(&big), big.focused());
        laptop.unpack(big.pack_all(), Some("DP-1"));
        settle(&mut laptop);
        assert_eq!(numbers(&laptop), [vec![1], vec![2], vec![3], vec![]]);
        assert_eq!(laptop.focused(), Some(IDS[0]), "what was shown still is");
        inside(&laptop);

        let mut back = world(3840.0, 2160.0, &[]);
        back.move_in(laptop.pack_for("DP-1"));
        settle(&mut back);
        settle(&mut laptop);
        assert_eq!((numbers(&back), back.focused()), before);
        assert_eq!(numbers(&laptop), [vec![1], vec![]]);
        inside(&back);
    }

    #[test]
    fn stacks_and_put_away_windows_go_along() {
        let mut laptop = world(1920.0, 1200.0, &[]);
        let mut big = world(3840.0, 2160.0, &IDS);
        act(&mut big, Action::Tuck);
        act(&mut big, Action::Stack);
        act(&mut big, Action::Pip);
        laptop.unpack(big.pack_all(), Some("DP-1"));
        settle(&mut laptop);
        assert!(big.windows.is_empty() && big.stacks.is_empty());
        assert_eq!(laptop.shelf().len(), 1);
        assert_eq!(laptop.windows.len(), 4);
        assert!(IDS.iter().all(|id| laptop.contains(*id)));
        inside(&laptop);
    }

    #[test]
    fn one_window_can_go_to_the_other_monitor() {
        let mut laptop = world(1920.0, 1200.0, &IDS[..2]);
        let mut big = world(3840.0, 2160.0, &IDS[2..3]);
        let sent = laptop.send_away(IDS[1]).unwrap();
        big.receive(sent);
        settle(&mut laptop);
        settle(&mut big);
        assert_eq!(numbers(&laptop), [vec![1], vec![]]);
        assert_eq!(numbers(&big), [vec![3, 2], vec![]]);
        assert_eq!(big.focused(), Some(IDS[1]));
        assert!(laptop.send_away(IDS[1]).is_none());
        inside(&big);
    }

    #[test]
    fn floating_windows_keep_their_corner() {
        let (small, large) = (
            Rect::new(0.0, 0.0, 1000.0, 1000.0),
            Rect::new(0.0, 0.0, 2000.0, 1500.0),
        );
        let corner = Rect::new(1700.0, 1300.0, 300.0, 200.0);
        let moved = refit(corner, large, small);
        assert_eq!(moved, Rect::new(700.0, 800.0, 300.0, 200.0));
        assert_eq!(refit(moved, small, large), corner);
    }
}
