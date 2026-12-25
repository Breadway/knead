//! One monitor's workspaces and the windows on them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    action::{Action, Direction, WorkspaceRef},
    config::Look,
    geom::{Point, Rect},
    spring::Spring,
    tree::{Node, Side},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WindowId(pub u64);

type WorkspaceId = u64;

/// Space between workspaces while they slide past.
const WORKSPACE_GAP: f64 = 60.0;
const PIXEL: f64 = 0.2;
const FRACTION: f64 = 0.0005;

#[derive(Debug, Clone)]
struct Workspace {
    id: WorkspaceId,
    tree: Option<Node>,
    /// Back to front.
    floating: Vec<WindowId>,
    /// Most recently focused last.
    history: Vec<WindowId>,
    fullscreen: Option<WindowId>,
}

impl Workspace {
    fn new(id: WorkspaceId) -> Self {
        Self {
            id,
            tree: None,
            floating: Vec::new(),
            history: Vec::new(),
            fullscreen: None,
        }
    }

    fn focused(&self) -> Option<WindowId> {
        self.history.last().copied()
    }

    fn is_empty(&self) -> bool {
        self.history.is_empty()
    }
}

#[derive(Debug, Clone)]
struct Motion {
    x: Spring,
    y: Spring,
    w: Spring,
    h: Spring,
}

impl Motion {
    fn at(r: Rect) -> Self {
        Self {
            x: Spring::at(r.x, PIXEL),
            y: Spring::at(r.y, PIXEL),
            w: Spring::at(r.w, PIXEL),
            h: Spring::at(r.h, PIXEL),
        }
    }

    fn all(&mut self) -> [&mut Spring; 4] {
        [&mut self.x, &mut self.y, &mut self.w, &mut self.h]
    }

    fn now(&self) -> Rect {
        Rect::new(
            self.x.value,
            self.y.value,
            self.w.value.max(1.0),
            self.h.value.max(1.0),
        )
    }

    fn target(&self) -> Rect {
        Rect::new(self.x.target, self.y.target, self.w.target, self.h.target)
    }

    fn aim(&mut self, r: Rect) {
        self.x.target = r.x;
        self.y.target = r.y;
        self.w.target = r.w;
        self.h.target = r.h;
    }

    fn moving(&self) -> bool {
        !(self.x.settled() && self.y.settled() && self.w.settled() && self.h.settled())
    }
}

#[derive(Debug, Clone)]
struct Win {
    workspace: WorkspaceId,
    motion: Motion,
    alpha: Spring,
    float: Option<Rect>,
    pseudo: bool,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    id: WindowId,
    /// Where in the window it was picked up, from 0 to 1.
    grip: Point,
    size: (f64, f64),
    pointer: Point,
    was_float: bool,
}

/// A window to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub id: WindowId,
    pub rect: Rect,
    pub alpha: f32,
    pub focused: bool,
    pub fullscreen: bool,
    pub moving: bool,
    /// Floating or being dragged, so above the tiled windows.
    pub lifted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowState {
    pub id: WindowId,
    pub rect: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    pub focused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceState {
    pub number: usize,
    pub active: bool,
    pub windows: Vec<WindowState>,
}

#[derive(Debug)]
pub struct World {
    pub look: Look,
    screen: Rect,
    workspaces: Vec<Workspace>,
    active: usize,
    next_workspace: WorkspaceId,
    /// Which workspace is on screen, as a position along the strip.
    view: Spring,
    windows: BTreeMap<WindowId, Win>,
    last: Option<WindowId>,
    drag: Option<Drag>,
}

impl World {
    pub fn new(screen: Rect, look: Look) -> Self {
        Self {
            look,
            screen,
            workspaces: vec![Workspace::new(1)],
            active: 0,
            next_workspace: 2,
            view: Spring::at(0.0, FRACTION),
            windows: BTreeMap::new(),
            last: None,
            drag: None,
        }
    }

    pub fn set_screen(&mut self, screen: Rect) {
        if self.screen == screen {
            return;
        }
        self.screen = screen;
        self.relayout();
        // The outer window is being resized by hand, so follow it directly.
        for win in self.windows.values_mut() {
            for s in win.motion.all() {
                s.snap(s.target);
            }
        }
    }

    pub fn set_look(&mut self, look: Look) {
        self.look = look;
        self.relayout();
    }

    pub fn focused(&self) -> Option<WindowId> {
        self.workspaces[self.active].focused()
    }

    pub fn contains(&self, id: WindowId) -> bool {
        self.windows.contains_key(&id)
    }

    /// Where a window is heading. This is the size its app should draw at.
    pub fn target(&self, id: WindowId) -> Option<Rect> {
        self.windows.get(&id).map(|w| w.motion.target())
    }

    pub fn is_fullscreen(&self, id: WindowId) -> bool {
        self.workspaces.iter().any(|w| w.fullscreen == Some(id))
    }

    pub fn is_floating(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.float.is_some())
    }

    fn area(&self) -> Rect {
        self.screen.inset(self.look.gap_out)
    }

    fn gap(&self) -> f64 {
        // Hyprland counts gaps_in on both sides of each divider.
        self.look.gap_in * 2.0
    }

    fn index_of(&self, workspace: WorkspaceId) -> usize {
        self.workspaces
            .iter()
            .position(|w| w.id == workspace)
            .unwrap_or(self.active)
    }

    fn place_new(&self, tree: &mut Option<Node>, id: WindowId, focus: Option<WindowId>) {
        let Some(node) = tree else {
            *tree = Some(Node::Leaf(id));
            return;
        };
        let mut rects = Vec::new();
        node.place(self.area(), self.gap(), &mut rects);
        let Some((at, rect)) = rects
            .iter()
            .find(|(leaf, _)| Some(*leaf) == focus)
            .or(rects.last())
            .copied()
        else {
            return;
        };
        let side = if rect.w > rect.h {
            Side::Right
        } else {
            Side::Bottom
        };
        node.insert(id, at, side);
    }

    /// The size a new window will get, so it can draw correctly the first time.
    pub fn next_size(&self) -> Rect {
        let workspace = &self.workspaces[self.active];
        let id = WindowId(u64::MAX);
        let mut tree = workspace.tree.clone();
        self.place_new(&mut tree, id, workspace.focused());
        let mut rects = Vec::new();
        if let Some(tree) = tree {
            tree.place(self.area(), self.gap(), &mut rects);
        }
        rects
            .into_iter()
            .find(|(leaf, _)| *leaf == id)
            .map_or(self.area(), |(_, r)| r)
            .rounded()
    }

    /// Show a new window. A `float` size opens it floating in the middle.
    pub fn open(&mut self, id: WindowId, float: Option<(f64, f64)>) {
        if self.windows.contains_key(&id) {
            return;
        }
        let area = self.area();
        let float = float.map(|(w, h)| {
            let (w, h) = (w.min(area.w), h.min(area.h));
            Rect::new(
                area.x + (area.w - w) / 2.0,
                area.y + (area.h - h) / 2.0,
                w,
                h,
            )
        });
        let workspace = &self.workspaces[self.active];
        let (ws, focus) = (workspace.id, workspace.focused());
        let mut tree = workspace.tree.clone();
        if float.is_none() {
            self.place_new(&mut tree, id, focus);
        }
        let workspace = &mut self.workspaces[self.active];
        workspace.tree = tree;
        workspace.fullscreen = None;
        if float.is_some() {
            workspace.floating.push(id);
        }
        self.windows.insert(
            id,
            Win {
                workspace: ws,
                motion: Motion::at(area),
                alpha: Spring::at(0.0, FRACTION),
                float,
                pseudo: false,
            },
        );
        self.focus(id);
        self.relayout();
        let win = self.windows.get_mut(&id).expect("just inserted");
        let target = win.motion.target();
        win.motion = Motion::at(target.scaled(0.88, 0.88));
        win.motion.aim(target);
        win.alpha.target = 1.0;
        self.tidy();
    }

    pub fn close(&mut self, id: WindowId) {
        if self.windows.remove(&id).is_none() {
            return;
        }
        self.detach(id);
        self.drag = self.drag.filter(|d| d.id != id);
        self.last = self.last.filter(|l| *l != id);
        self.relayout();
        self.tidy();
    }

    fn detach(&mut self, id: WindowId) {
        for w in &mut self.workspaces {
            w.tree = w.tree.take().and_then(|t| t.without(id));
            w.floating.retain(|f| *f != id);
            w.history.retain(|f| *f != id);
            w.fullscreen = w.fullscreen.filter(|f| *f != id);
        }
    }

    pub fn focus(&mut self, id: WindowId) {
        let Some(win) = self.windows.get(&id) else {
            return;
        };
        let index = self.index_of(win.workspace);
        let before = self.focused();
        let workspace = &mut self.workspaces[index];
        workspace.history.retain(|f| *f != id);
        workspace.history.push(id);
        if let Some(at) = workspace.floating.iter().position(|f| *f == id) {
            workspace.floating.remove(at);
            workspace.floating.push(id);
        }
        if before.is_some() && before != Some(id) {
            self.last = before;
        }
    }

    fn show(&mut self, index: usize) {
        if index == self.active {
            return;
        }
        self.last = self.focused().or(self.last);
        self.active = index;
        self.view.target = index as f64;
    }

    /// Workspaces appear as needed: there is always one empty one at the end,
    /// and empty ones elsewhere go away once they are out of sight.
    fn tidy(&mut self) {
        if self.workspaces.last().is_none_or(|w| !w.is_empty()) {
            self.workspaces.push(Workspace::new(self.next_workspace));
            self.next_workspace += 1;
        }
        if !self.view.settled() || self.drag.is_some() {
            return;
        }
        let mut index = 0;
        while index + 1 < self.workspaces.len() {
            if index != self.active && self.workspaces[index].is_empty() {
                self.workspaces.remove(index);
                if index < self.active {
                    self.active -= 1;
                    self.view.snap(self.active as f64);
                }
            } else {
                index += 1;
            }
        }
    }

    fn relayout(&mut self) {
        let (area, gap, screen) = (self.area(), self.gap(), self.screen);
        let mut targets = Vec::new();
        for w in &self.workspaces {
            let start = targets.len();
            if let Some(tree) = &w.tree {
                tree.place(area, gap, &mut targets);
            }
            for (id, rect) in &mut targets[start..] {
                if self.windows.get(id).is_some_and(|w| w.pseudo) {
                    *rect = rect.scaled(0.7, 0.76);
                }
            }
            for id in &w.floating {
                if let Some(float) = self.windows.get(id).and_then(|w| w.float) {
                    targets.push((*id, float));
                }
            }
            if let Some(id) = w.fullscreen {
                targets.retain(|(other, _)| *other != id);
                targets.push((id, screen));
            }
        }
        if let Some(d) = self.drag {
            targets.retain(|(id, _)| *id != d.id);
            targets.push((d.id, d.rect()));
        }
        for (id, rect) in targets {
            if let Some(win) = self.windows.get_mut(&id) {
                win.motion.aim(rect.rounded());
            }
        }
    }

    pub fn animating(&self) -> bool {
        !self.view.settled()
            || self
                .windows
                .values()
                .any(|w| w.motion.moving() || !w.alpha.settled())
    }

    /// Advance every animation. Returns true while something is still moving.
    pub fn step(&mut self, dt: f64) -> bool {
        let spring = self.look.spring;
        self.view.step(spring, dt);
        for win in self.windows.values_mut() {
            for s in win.motion.all() {
                s.step(spring, dt);
            }
            win.alpha.step(spring, dt);
        }
        if self.view.settled() {
            self.tidy();
        }
        self.animating()
    }

    /// Everything on screen, front to back.
    pub fn visible(&self) -> Vec<Placed> {
        let stride = self.screen.w + WORKSPACE_GAP;
        let focused = self.focused();
        let mut out = Vec::new();
        for (index, w) in self.workspaces.iter().enumerate() {
            let shift = (index as f64 - self.view.value) * stride;
            let mut order: Vec<WindowId> = Vec::new();
            order.extend(self.drag.map(|d| d.id).filter(|id| w.history.contains(id)));
            order.extend(w.fullscreen);
            order.extend(w.floating.iter().rev());
            // Tiles keep a fixed order, because reordering them means drawing
            // them all again. The focused one goes on top only while it moves.
            let mut tiles = w.history.clone();
            tiles.sort_by_key(|id| {
                let on_top = w.focused() == Some(*id) && self.windows[id].motion.moving();
                std::cmp::Reverse((on_top, *id))
            });
            order.extend(tiles);
            let mut seen = Vec::with_capacity(order.len());
            for id in order {
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id);
                let win = &self.windows[&id];
                let mut rect = win.motion.now();
                rect.x += shift;
                if rect.overlaps(&self.screen) {
                    out.push(Placed {
                        id,
                        rect,
                        alpha: win.alpha.value.clamp(0.0, 1.0) as f32,
                        focused: focused == Some(id),
                        fullscreen: w.fullscreen == Some(id),
                        moving: win.motion.moving(),
                        lifted: win.float.is_some() || self.drag.is_some_and(|d| d.id == id),
                    });
                }
            }
        }
        out
    }

    fn neighbour(&self, direction: Direction) -> Option<WindowId> {
        let from = self.target(self.focused()?)?.centre();
        let (dx, dy) = match direction {
            Direction::Left => (-1.0, 0.0),
            Direction::Right => (1.0, 0.0),
            Direction::Up => (0.0, -1.0),
            Direction::Down => (0.0, 1.0),
        };
        self.workspaces[self.active]
            .history
            .iter()
            .filter_map(|id| {
                let to = self.target(*id)?.centre();
                let (x, y) = (to.x - from.x, to.y - from.y);
                let along = x * dx + y * dy;
                let across = (x * dy + y * dx).abs();
                (along > 1.0).then_some((*id, along + across * 2.0))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    fn resolve(&self, workspace: WorkspaceRef) -> usize {
        let last = self.workspaces.len() - 1;
        match workspace {
            WorkspaceRef::Number(n) => (n as usize).saturating_sub(1).min(last),
            WorkspaceRef::Relative(n) => self.active.saturating_add_signed(n as isize).min(last),
        }
    }

    /// Carry out a window action. An error says why nothing happened.
    pub fn apply(&mut self, action: &Action) -> Result<(), String> {
        let focused = || self.focused().ok_or("no window is focused");
        match action {
            Action::Focus {
                workspace: Some(to),
                direction: None,
            } => self.show(self.resolve(*to)),
            Action::Focus {
                direction: Some(direction),
                workspace: None,
            } => {
                focused()?;
                let to = self
                    .neighbour(*direction)
                    .ok_or("no window in that direction")?;
                self.workspaces[self.active].fullscreen = None;
                self.focus(to);
            }
            Action::Focus { .. } => {
                return Err("focus needs either a direction or a workspace".into());
            }
            Action::FocusLast => {
                let id = self.last.ok_or("no previous window")?;
                let index = self.index_of(self.windows[&id].workspace);
                self.show(index);
                self.focus(id);
            }
            Action::Move { workspace } => {
                let id = focused()?;
                let to = self.resolve(*workspace);
                if to == self.active {
                    return Ok(());
                }
                self.send(id, to);
            }
            Action::MoveDir { direction } => {
                let id = focused()?;
                let other = self
                    .neighbour(*direction)
                    .ok_or("no window in that direction")?;
                if self.is_floating(id) || self.is_floating(other) {
                    return Err("only tiled windows can swap places".into());
                }
                if let Some(tree) = &mut self.workspaces[self.active].tree {
                    tree.swap(id, other);
                }
            }
            Action::ResizeDir { x, y } => {
                let id = focused()?;
                self.resize(id, *x, *y);
            }
            Action::Float => {
                let id = focused()?;
                self.toggle_float(id);
            }
            Action::Fullscreen => {
                let id = focused()?;
                let w = &mut self.workspaces[self.active];
                w.fullscreen = (w.fullscreen != Some(id)).then_some(id);
            }
            Action::Pseudo => {
                let id = focused()?;
                if let Some(win) = self.windows.get_mut(&id) {
                    win.pseudo = !win.pseudo;
                }
            }
            Action::Layout { layout } if layout == "togglesplit" => {
                let id = focused()?;
                let tree = self.workspaces[self.active].tree.as_mut();
                if !tree.is_some_and(|t| t.toggle_axis(id)) {
                    return Err("that window is not part of a split".into());
                }
            }
            Action::Layout { layout } => return Err(format!("unknown layout \"{layout}\"")),
            Action::Drag | Action::Resize => return Err("that only works with the mouse".into()),
            Action::Exec { .. } | Action::Close | Action::Exit | Action::Call(_) => {
                return Err("not a layout action".into());
            }
        }
        self.relayout();
        self.tidy();
        Ok(())
    }

    /// Send a window to another workspace and follow it there.
    fn send(&mut self, id: WindowId, to: usize) {
        let shift = (to as f64 - self.active as f64) * (self.screen.w + WORKSPACE_GAP);
        self.detach(id);
        let mut tree = self.workspaces[to].tree.clone();
        let float = self.is_floating(id);
        if !float {
            let focus = self.workspaces[to].focused();
            self.place_new(&mut tree, id, focus);
        }
        let workspace = &mut self.workspaces[to];
        workspace.tree = tree;
        workspace.fullscreen = None;
        if float {
            workspace.floating.push(id);
        }
        let ws = workspace.id;
        if let Some(win) = self.windows.get_mut(&id) {
            win.workspace = ws;
            // Stay where it is on screen while the workspaces slide under it.
            win.motion.x.value -= shift;
        }
        self.show(to);
        self.focus(id);
    }

    fn toggle_float(&mut self, id: WindowId) {
        let area = self.area();
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        let floating = win.float.is_none();
        win.float = floating.then(|| area.scaled(0.6, 0.7).rounded());
        let index = self.index_of(self.windows[&id].workspace);
        let focus = self.workspaces[index]
            .history
            .iter()
            .rev()
            .find(|f| **f != id)
            .copied();
        let mut tree = self.workspaces[index].tree.take();
        if floating {
            tree = tree.and_then(|t| t.without(id));
        } else {
            self.place_new(&mut tree, id, focus);
        }
        let workspace = &mut self.workspaces[index];
        workspace.tree = tree;
        workspace.floating.retain(|f| *f != id);
        if floating {
            workspace.floating.push(id);
        }
    }

    pub fn resize(&mut self, id: WindowId, dx: f64, dy: f64) {
        let (area, gap) = (self.area(), self.gap());
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        if let Some(float) = &mut win.float {
            float.w = (float.w + dx).max(120.0);
            float.h = (float.h + dy).max(80.0);
        } else {
            let index = self.index_of(self.windows[&id].workspace);
            if let Some(tree) = &mut self.workspaces[index].tree {
                tree.resize(id, area, gap, &mut (dx, dy));
            }
        }
        self.relayout();
    }

    /// Pick a window up with the pointer.
    pub fn drag_start(&mut self, id: WindowId, pointer: Point) {
        let Some(win) = self.windows.get(&id) else {
            return;
        };
        let now = win.motion.now();
        let was_float = win.float.is_some();
        let shrink = if was_float {
            1.0
        } else {
            (440.0 / now.w).min(1.0)
        };
        self.drag = Some(Drag {
            id,
            grip: Point {
                x: ((pointer.x - now.x) / now.w).clamp(0.0, 1.0),
                y: ((pointer.y - now.y) / now.h).clamp(0.0, 1.0),
            },
            size: (now.w * shrink, now.h * shrink),
            pointer,
            was_float,
        });
        let w = &mut self.workspaces[self.active];
        w.tree = w.tree.take().and_then(|t| t.without(id));
        w.fullscreen = None;
        self.relayout();
    }

    pub fn drag_move(&mut self, pointer: Point) {
        if let Some(d) = &mut self.drag {
            d.pointer = pointer;
            self.relayout();
        }
    }

    /// Let go: beside whichever window is under the pointer, on the near side.
    pub fn drag_end(&mut self) {
        let Some(d) = self.drag.take() else {
            return;
        };
        if d.was_float {
            if let Some(win) = self.windows.get_mut(&d.id) {
                win.float = Some(d.rect());
            }
        } else {
            let mut tree = self.workspaces[self.active].tree.take();
            let mut rects = Vec::new();
            if let Some(t) = &tree {
                t.place(self.area(), self.gap(), &mut rects);
            }
            let under = rects.into_iter().find(|(_, r)| r.contains(d.pointer));
            match (&mut tree, under) {
                (Some(t), Some((at, r))) => {
                    let u = (d.pointer.x - r.x) / r.w - 0.5;
                    let v = (d.pointer.y - r.y) / r.h - 0.5;
                    let side = match (u.abs() > v.abs(), u < 0.0, v < 0.0) {
                        (true, true, _) => Side::Left,
                        (true, false, _) => Side::Right,
                        (false, _, true) => Side::Top,
                        (false, _, false) => Side::Bottom,
                    };
                    t.insert(d.id, at, side);
                }
                _ => self.place_new(&mut tree, d.id, None),
            }
            self.workspaces[self.active].tree = tree;
        }
        self.focus(d.id);
        self.relayout();
        self.tidy();
    }

    pub fn state(&self) -> Vec<WorkspaceState> {
        self.workspaces
            .iter()
            .enumerate()
            .map(|(index, w)| WorkspaceState {
                number: index + 1,
                active: index == self.active,
                windows: w
                    .history
                    .iter()
                    .map(|id| WindowState {
                        id: *id,
                        rect: self.windows[id].motion.target(),
                        floating: self.windows[id].float.is_some(),
                        fullscreen: w.fullscreen == Some(*id),
                        focused: index == self.active && w.focused() == Some(*id),
                    })
                    .collect(),
            })
            .collect()
    }
}

impl Drag {
    fn rect(&self) -> Rect {
        Rect::new(
            self.pointer.x - self.grip.x * self.size.0,
            self.pointer.y - self.grip.y * self.size.1,
            self.size.0,
            self.size.1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WindowId = WindowId(1);
    const B: WindowId = WindowId(2);
    const C: WindowId = WindowId(3);

    fn world(windows: &[WindowId]) -> World {
        let look = Look {
            gap_in: 5.0,
            gap_out: 10.0,
            ..Look::default()
        };
        let mut w = World::new(Rect::new(0.0, 0.0, 1920.0, 1200.0), look);
        for id in windows {
            w.open(*id, None);
        }
        settle(&mut w);
        w
    }

    fn settle(w: &mut World) {
        for _ in 0..600 {
            if !w.step(1.0 / 60.0) {
                return;
            }
        }
        panic!("animations never settled");
    }

    fn go(n: u32) -> Action {
        Action::Focus {
            direction: None,
            workspace: Some(WorkspaceRef::Number(n)),
        }
    }

    fn look_to(direction: Direction) -> Action {
        Action::Focus {
            direction: Some(direction),
            workspace: None,
        }
    }

    #[test]
    fn windows_tile_without_overlapping() {
        let mut ids: Vec<_> = (1..=9).map(WindowId).collect();
        let w = world(&ids);
        for (i, a) in ids.iter().enumerate() {
            for b in &ids[i + 1..] {
                assert!(!w.target(*a).unwrap().overlaps(&w.target(*b).unwrap()));
            }
        }
        ids.truncate(3);
        let w = world(&ids);
        assert_eq!(w.target(A), Some(Rect::new(10.0, 10.0, 945.0, 1180.0)));
        assert_eq!(w.target(B), Some(Rect::new(965.0, 10.0, 945.0, 585.0)));
        assert_eq!(w.target(C), Some(Rect::new(965.0, 605.0, 945.0, 585.0)));
    }

    #[test]
    fn a_new_window_is_told_its_size_in_advance() {
        let mut w = world(&[A, B]);
        let predicted = w.next_size();
        w.open(C, None);
        assert_eq!(w.target(C), Some(predicted));
    }

    #[test]
    fn closing_gives_space_back_and_focuses_the_last_window() {
        let mut w = world(&[A, B, C]);
        w.apply(&look_to(Direction::Left)).unwrap();
        assert_eq!(w.focused(), Some(A));
        w.close(A);
        assert_eq!(w.focused(), Some(C));
        assert_eq!(w.target(B).unwrap().w, 1900.0);
        w.close(B);
        w.close(C);
        assert_eq!(w.target(A), None);
        assert_eq!(w.next_size(), Rect::new(10.0, 10.0, 1900.0, 1180.0));
    }

    #[test]
    fn direction_actions_say_when_there_is_nowhere_to_go() {
        let mut w = world(&[A, B]);
        assert!(w.apply(&look_to(Direction::Right)).is_err());
        let left = w.target(A);
        w.apply(&Action::MoveDir {
            direction: Direction::Left,
        })
        .unwrap();
        assert_eq!(w.target(B), left);
        assert!(world(&[]).apply(&Action::Float).is_err());
    }

    #[test]
    fn workspaces_come_and_go() {
        let mut w = world(&[A]);
        assert_eq!(w.state().len(), 2, "one used, one spare");
        w.apply(&go(9)).unwrap();
        settle(&mut w);
        assert_eq!(w.state().len(), 2, "9 means the spare one for now");
        w.open(B, None);
        assert_eq!(w.state().len(), 3);
        w.close(A);
        settle(&mut w);
        let state = w.state();
        assert_eq!(state.len(), 2, "the empty first workspace went away");
        assert!(state[0].active);
        assert_eq!(w.focused(), Some(B));
    }

    #[test]
    fn sending_a_window_follows_it_without_a_jump() {
        let mut w = world(&[A, B]);
        let before = w.visible().iter().find(|p| p.id == B).unwrap().rect;
        w.apply(&Action::Move {
            workspace: WorkspaceRef::Number(2),
        })
        .unwrap();
        let after = w.visible().iter().find(|p| p.id == B).unwrap().rect;
        assert!((before.x - after.x).abs() < 0.001);
        settle(&mut w);
        assert_eq!(w.visible().len(), 1);
        w.apply(&Action::FocusLast).unwrap();
        settle(&mut w);
        assert_eq!(w.focused(), Some(A));
    }

    #[test]
    fn dragging_drops_on_the_near_side() {
        let mut w = world(&[A, B]);
        w.drag_start(A, Point { x: 100.0, y: 100.0 });
        assert_eq!(w.target(B).unwrap().w, 1900.0, "the rest close up");
        w.drag_move(Point {
            x: 960.0,
            y: 1150.0,
        });
        w.drag_end();
        assert!(w.target(A).unwrap().y > w.target(B).unwrap().y);
        settle(&mut w);
        w.drag_start(A, Point { x: 100.0, y: 900.0 });
        w.close(A);
        w.drag_end();
        assert_eq!(w.target(B).unwrap().h, 1180.0);
    }

    #[test]
    fn floating_fullscreen_and_resize() {
        let mut w = world(&[A, B]);
        w.apply(&Action::Fullscreen).unwrap();
        assert_eq!(w.target(B), Some(Rect::new(0.0, 0.0, 1920.0, 1200.0)));
        assert_eq!(w.visible()[0].id, B);
        w.apply(&Action::Fullscreen).unwrap();
        w.apply(&Action::ResizeDir { x: -100.0, y: 0.0 }).unwrap();
        assert_eq!(w.target(B).unwrap().w, 1045.0);
        w.apply(&Action::Float).unwrap();
        assert_eq!(w.target(A).unwrap().w, 1900.0);
        assert!(w.is_floating(B));
        w.apply(&Action::Float).unwrap();
        assert!(!w.is_floating(B));
        assert!(w.target(A).unwrap().w < 1000.0);
    }

    #[test]
    fn focus_does_not_reorder_tiles() {
        let mut w = world(&[A, B, C]);
        let order = |w: &World| w.visible().iter().map(|p| p.id).collect::<Vec<_>>();
        let before = order(&w);
        w.focus(A);
        assert_eq!(order(&w), before);
        w.apply(&Action::Float).unwrap();
        settle(&mut w);
        assert_eq!(order(&w)[0], A, "but floating windows are in front");
    }

    #[test]
    fn an_idle_world_stays_still() {
        let mut w = world(&[A, B, C]);
        assert!(!w.animating());
        let before = w.visible();
        assert!(!w.step(5.0));
        assert_eq!(before, w.visible());
    }
}
