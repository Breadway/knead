//! One monitor's workspaces and the windows on them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    action::{Action, Direction, WorkspaceRef},
    config::Look,
    geom::{Point, Rect},
    layout::{Layout, Shape},
    motion::Motion,
    spring::Spring,
    tree::{Node, Side},
};

mod spaces;

pub use spaces::Luggage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WindowId(pub u64);

type WorkspaceId = u64;

/// Space between workspaces while they slide past.
const WORKSPACE_GAP: f64 = 60.0;
const FRACTION: f64 = 0.0005;
/// Dropping a window this close to the bar puts it away there.
const BAR_EDGE: f64 = 4.0;
const PIP_SIZE: (f64, f64) = (320.0, 230.0);

#[derive(Debug, Clone)]
struct Workspace {
    id: WorkspaceId,
    tree: Option<Node>,
    /// Back to front.
    floating: Vec<WindowId>,
    /// Most recently focused last.
    history: Vec<WindowId>,
    fullscreen: Option<WindowId>,
    /// The monitor it goes back to when that is plugged in again.
    home: Option<String>,
    was_shown: bool,
    /// Windows are on their way to it.
    expected: bool,
    name: Option<String>,
}

impl Workspace {
    fn new(id: WorkspaceId) -> Self {
        Self {
            id,
            tree: None,
            floating: Vec::new(),
            history: Vec::new(),
            fullscreen: None,
            home: None,
            was_shown: false,
            expected: false,
            name: None,
        }
    }

    fn focused(&self) -> Option<WindowId> {
        self.history.last().copied()
    }

    fn is_empty(&self) -> bool {
        self.history.is_empty()
    }
}

/// What is special about a window from the start.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Opening {
    /// It never has the keyboard.
    pub quiet: bool,
    /// It is on every workspace, above the rest.
    pub pinned: bool,
    /// Where its corner goes, if it floats. Below 0 counts from the right or
    /// the bottom of the screen.
    pub at: Option<(f64, f64)>,
    /// It has a strip of the screen to itself. It has to be pinned as well.
    pub beside: Option<Beside>,
}

/// A strip along one side that other windows make room for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beside {
    pub right: bool,
    /// Width over height of what the app shows. The strip is as tall as it
    /// can be, and this says how wide.
    pub shape: f64,
}

#[derive(Debug, Clone)]
struct Win {
    workspace: WorkspaceId,
    motion: Motion,
    alpha: Spring,
    float: Option<Rect>,
    pseudo: bool,
    quiet: bool,
    /// Only counts while it floats. See [`World::is_pinned`].
    pinned: bool,
    /// Only counts while it is pinned. See [`World::strip`].
    beside: Option<Beside>,
    /// Its motion is in screen coordinates, not its workspace's.
    loose: bool,
    /// The size its app keeps while it is only a picture.
    kept: Option<(f64, f64)>,
}

/// Windows sharing one tile. Only the active one has a place in the layout.
#[derive(Debug, Clone)]
pub(crate) struct Stack {
    pub(crate) members: Vec<WindowId>,
    pub(crate) active: WindowId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Corner {
    pub right: bool,
    pub bottom: bool,
}

/// Where a workspace is drawn: scaled, then moved.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    x: f64,
    y: f64,
    scale: f64,
}

impl Pose {
    fn apply(&self, r: Rect) -> Rect {
        let s = self.scale;
        Rect::new(self.x + r.x * s, self.y + r.y * s, r.w * s, r.h * s)
    }

    fn undo(&self, p: Point) -> Point {
        Point {
            x: (p.x - self.x) / self.scale,
            y: (p.y - self.y) / self.scale,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Drop {
    Beside(WindowId, Side),
    Onto(WindowId),
}

/// Where a dragged window will land.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preview {
    pub rect: Rect,
    pub scale: f64,
    pub alpha: f32,
    /// It will join the window there as a tab.
    pub stack: bool,
}

/// The tabs above a stack, left to right.
#[derive(Debug, Clone, PartialEq)]
pub struct Tabs {
    pub tabs: Vec<(WindowId, Rect)>,
    pub active: WindowId,
    pub scale: f64,
}

/// One workspace in the overview.
#[derive(Debug, Clone, PartialEq)]
pub struct Plate {
    pub number: usize,
    pub rect: Rect,
    pub scale: f64,
    pub alpha: f32,
    /// The current one, or the one a window is being dragged over.
    pub lit: bool,
    pub name: Option<String>,
    pub windows: Vec<WindowId>,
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
    /// How much smaller than usual its frame is drawn.
    pub scale: f64,
    /// Only a picture: the app is not drawing at this size.
    pub picture: bool,
    /// Already gone, and fading out.
    pub closed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowState {
    pub id: WindowId,
    pub rect: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    pub focused: bool,
    /// The other windows in its stack, and itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<WindowId>,
    /// Behind another window in its stack.
    pub hidden: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceState {
    pub number: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub active: bool,
    pub windows: Vec<WindowState>,
}

#[derive(Debug)]
pub struct World {
    pub look: Look,
    screen: Rect,
    workspaces: Vec<Workspace>,
    /// The names of the workspaces that rules send windows to, in order.
    places: Vec<String>,
    /// The ones of those that are on other screens.
    away: Vec<String>,
    active: usize,
    next_workspace: WorkspaceId,
    /// Which workspace is on screen, as a position along the strip.
    view: Spring,
    windows: BTreeMap<WindowId, Win>,
    last: Option<WindowId>,
    drag: Option<Drag>,
    drop: Option<Drop>,
    preview: Option<(Motion, Spring, bool)>,
    stacks: Vec<Stack>,
    /// Put away in the bar, oldest first.
    shelf: Vec<WindowId>,
    shelf_at: Point,
    pips: Vec<(WindowId, Corner)>,
    /// How far the overview is open, from 0 to 1.
    over: Spring,
    over_open: bool,
    /// How far fingers have moved the workspaces.
    swipe: Option<f64>,
    revealing: bool,
    /// Kept clear for bars: top, right, bottom, left.
    reserved: [f64; 4],
    /// Gone, but still fading out.
    closing: Vec<(WindowId, Motion, Spring)>,
}

impl World {
    pub fn new(screen: Rect, look: Look) -> Self {
        Self {
            look,
            screen,
            workspaces: vec![Workspace::new(1)],
            places: Vec::new(),
            away: Vec::new(),
            active: 0,
            next_workspace: 2,
            view: Spring::at(0.0, FRACTION),
            windows: BTreeMap::new(),
            last: None,
            drag: None,
            drop: None,
            preview: None,
            stacks: Vec::new(),
            shelf: Vec::new(),
            shelf_at: Point {
                x: screen.w / 2.0,
                y: 20.0,
            },
            pips: Vec::new(),
            over: Spring::at(0.0, FRACTION),
            over_open: false,
            swipe: None,
            revealing: false,
            reserved: [0.0; 4],
            closing: Vec::new(),
        }
    }

    /// Space that bars keep for themselves: top, right, bottom, left.
    pub fn set_reserved(&mut self, reserved: [f64; 4]) {
        if self.reserved != reserved {
            self.reserved = reserved;
            self.relayout();
        }
    }

    /// Where in the bar windows go when they are put away.
    pub fn set_shelf_spot(&mut self, at: Point) {
        self.shelf_at = at;
        self.relayout();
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
        self.focused_on(&self.workspaces[self.active])
    }

    fn focused_on(&self, workspace: &Workspace) -> Option<WindowId> {
        let mut latest = workspace.history.iter().rev();
        latest.find(|id| self.takes_focus(**id)).copied()
    }

    pub fn takes_focus(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| !w.quiet)
    }

    /// Whether it is on every workspace.
    pub fn is_pinned(&self, id: WindowId) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|w| w.pinned && w.float.is_some())
            && self.stack_of(id).is_none()
    }

    /// A window fills the screen, whichever has the keyboard.
    pub fn is_covered(&self) -> bool {
        self.workspaces[self.active].fullscreen.is_some()
    }

    /// Without windows of its own. What is pinned goes wherever the user does.
    fn is_vacant(&self, workspace: &Workspace) -> bool {
        workspace.history.iter().all(|id| self.is_pinned(*id))
    }

    /// Ready for anything, as the one at the end always is.
    fn is_blank(&self, workspace: &Workspace) -> bool {
        workspace.name.is_none() && self.is_vacant(workspace)
    }

    /// Nobody would miss it: one for the rules is made again when needed.
    fn is_spare(&self, workspace: &Workspace) -> bool {
        workspace.is_empty() && (workspace.name.is_none() || self.place_of(workspace).is_some())
    }

    /// Which of the rules' workspaces this is, counting from 0.
    fn place_of(&self, workspace: &Workspace) -> Option<usize> {
        let name = workspace.name.as_ref()?;
        self.places.iter().position(|p| p == name)
    }

    /// The rules' workspaces keep their numbers while others are not there.
    fn number_of(&self, index: usize) -> usize {
        self.place_of(&self.workspaces[index]).map_or_else(
            || {
                let before = self.workspaces[..index].iter();
                let others = before.filter(|w| self.place_of(w).is_none());
                self.places.len() + others.count() + 1
            },
            |place| place + 1,
        )
    }

    fn numbered(&self, number: usize) -> Option<usize> {
        (0..self.workspaces.len()).find(|i| self.number_of(*i) == number)
    }

    /// The workspace `by` numbers from the one on show. One of the rules'
    /// workspaces that is closed is made, so that no number is jumped over.
    fn number_along(&mut self, by: i32) -> usize {
        let mut number = self.number_of(self.active) as isize + by as isize;
        while number >= 1 {
            if let Some(index) = self.numbered(number as usize) {
                return index;
            }
            let Some(name) = self.places.get(number as usize - 1) else {
                return self.workspaces.len() - 1;
            };
            if !self.away.contains(name) {
                let name = name.clone();
                self.add_named(name.clone(), None);
                return self.named(&name).unwrap_or(self.active);
            }
            number += by.signum() as isize;
        }
        self.active
    }

    /// Which of the rules' workspaces are on other screens, and so are not
    /// made here by stepping to their number.
    pub fn set_away(&mut self, names: Vec<String>) {
        self.away = names;
    }

    /// Bring what is pinned to the workspace on show.
    fn gather(&mut self) {
        let held = self.drag.map(|d| d.id);
        let elsewhere = self.workspaces.iter().enumerate();
        let elsewhere = elsewhere.filter(|(index, _)| *index != self.active);
        let away: Vec<WindowId> = elsewhere
            .flat_map(|(_, w)| &w.history)
            .filter(|id| Some(**id) != held && self.is_pinned(**id))
            .copied()
            .collect();
        for id in away {
            self.loosen(id);
            self.detach(id);
            self.settle_in(id, self.active);
            let workspace = &mut self.workspaces[self.active];
            workspace.floating.push(id);
            // The keyboard stays with the windows that are there.
            workspace.history.insert(0, id);
        }
    }

    /// Where a window is drawn from. What is pinned stays while its workspace
    /// slides.
    fn pose_of(&self, id: WindowId, index: usize) -> Pose {
        if self.over.value == 0.0 && self.is_pinned(id) {
            return Pose {
                x: 0.0,
                y: 0.0,
                scale: 1.0,
            };
        }
        self.pose(index)
    }

    pub fn contains(&self, id: WindowId) -> bool {
        self.windows.contains_key(&id)
    }

    /// Where a window is heading.
    pub fn target(&self, id: WindowId) -> Option<Rect> {
        self.windows.get(&id).map(|w| w.motion.target())
    }

    /// The size a window's app should draw at.
    pub fn app_size(&self, id: WindowId) -> Option<Rect> {
        let win = self.windows.get(&id)?;
        Some(match win.kept {
            Some((w, h)) => Rect::new(0.0, 0.0, w, h),
            None => win.motion.target(),
        })
    }

    pub fn is_fullscreen(&self, id: WindowId) -> bool {
        self.workspaces.iter().any(|w| w.fullscreen == Some(id))
    }

    pub fn is_floating(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.float.is_some())
    }

    /// Room for tiles: all of it, except for the strip at the side.
    pub fn area(&self) -> Rect {
        let mut area = self.whole_area();
        if let Some((_, beside, strip)) = self.strip() {
            let taken = strip.w + self.gap();
            area.w = (area.w - taken).max(1.0);
            if !beside.right {
                area.x += taken;
            }
        }
        area
    }

    /// The window with a strip to itself, and where that is. One at a time:
    /// any others only float.
    fn strip(&self) -> Option<(WindowId, Beside, Rect)> {
        let (id, beside) = self.windows.iter().find_map(|(id, win)| {
            let there = self.is_pinned(*id) && !self.shelf.contains(id) && !self.is_pip(*id);
            win.beside.filter(|_| there).map(|b| (*id, b))
        })?;
        let (all, frame) = (self.whole_area(), 2.0 * self.look.border);
        let w = ((all.h - frame) * beside.shape + frame).clamp(1.0, (all.w / 2.0).max(1.0));
        let x = if beside.right {
            all.x + all.w - w
        } else {
            all.x
        };
        Some((id, beside, Rect::new(x, all.y, w, all.h).rounded()))
    }

    fn is_strip(&self, id: WindowId) -> bool {
        self.strip().is_some_and(|(strip, ..)| strip == id)
    }

    /// Just out of sight, on the side the strip is on.
    fn beyond(&self, beside: Beside, r: Rect) -> Rect {
        let x = if beside.right {
            self.screen.x + self.screen.w + self.look.gap_out
        } else {
            self.screen.x - r.w - self.look.gap_out
        };
        Rect { x, ..r }
    }

    fn whole_area(&self) -> Rect {
        let ([top, right, bottom, left], s) = (self.reserved, self.screen);
        Rect::new(
            s.x + left,
            s.y + top,
            (s.w - left - right).max(1.0),
            (s.h - top - bottom).max(1.0),
        )
        .inset(self.look.gap_out)
    }

    fn stack_of(&self, id: WindowId) -> Option<usize> {
        self.stacks.iter().position(|s| s.members.contains(&id))
    }

    /// Behind another window in its stack.
    fn hidden(&self, id: WindowId) -> bool {
        self.stack_of(id)
            .is_some_and(|i| self.stacks[i].active != id)
    }

    fn members(&self, id: WindowId) -> Vec<WindowId> {
        self.stack_of(id)
            .map_or_else(|| vec![id], |i| self.stacks[i].members.clone())
    }

    /// Side by side as usual, or on a grid in the overview, or in between.
    fn pose(&self, index: usize) -> Pose {
        let s = self.screen;
        let x = (index as f64 - self.view.value) * (s.w + WORKSPACE_GAP);
        let strip = Pose {
            x,
            y: 0.0,
            scale: 1.0,
        };
        let p = self.over.value;
        if p == 0.0 {
            return strip;
        }
        let count = self.workspaces.len();
        let columns = (count as f64).sqrt().ceil() as usize;
        let rows = count.div_ceil(columns);
        let (c, r) = (columns as f64, rows as f64);
        let (side, between, below) = (60.0, 30.0, 54.0);
        let top = self.reserved[0] + 66.0;
        // The bar shows here even if it usually hides.
        let bar = |side: Side, reserved: f64| match self.look.bar_side == side {
            true => self.look.bar_depth().max(reserved),
            false => reserved,
        };
        let room = s.h - top - 24.0 - bar(Side::Bottom, self.reserved[2]);
        let left = bar(Side::Left, self.reserved[3]);
        let across = s.w - left - bar(Side::Right, self.reserved[1]);
        let scale = ((across - 2.0 * side - (c - 1.0) * between) / c / s.w)
            .min((room - (r - 1.0) * below) / r / s.h)
            .clamp(0.05, 0.62);
        let row = index / columns;
        let here = columns.min(count - row * columns) as f64;
        let (w, h) = (s.w * scale, s.h * scale);
        let grid = Pose {
            x: left
                + (across - here * w - (here - 1.0) * between) / 2.0
                + (index % columns) as f64 * (w + between),
            y: top + (room - r * h - (r - 1.0) * below) / 2.0 + row as f64 * (h + below),
            scale,
        };
        let mix = |a: f64, b: f64| a + (b - a) * p;
        Pose {
            x: mix(strip.x, grid.x),
            y: mix(strip.y, grid.y),
            scale: mix(1.0, grid.scale),
        }
    }

    /// Hold a window in place on screen while its workspace moves.
    fn loosen(&mut self, id: WindowId) {
        let Some(win) = self.windows.get(&id).filter(|w| !w.loose) else {
            return;
        };
        let pose = self.pose_of(id, self.index_of(win.workspace));
        if let Some(win) = self.windows.get_mut(&id) {
            win.motion.map(pose.scale, pose.x, pose.y);
            win.loose = true;
        }
    }

    /// Give a window back to a workspace, from wherever it is on screen.
    fn settle_in(&mut self, id: WindowId, index: usize) {
        self.loosen(id);
        let (pose, workspace) = (self.pose_of(id, index), self.workspaces[index].id);
        if let Some(win) = self.windows.get_mut(&id) {
            let s = 1.0 / pose.scale;
            win.motion.map(s, -pose.x * s, -pose.y * s);
            win.loose = false;
            win.kept = None;
            win.alpha.target = 1.0;
            win.workspace = workspace;
        }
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
    /// It grows out of `from`, or appears in place without one.
    pub fn open(&mut self, id: WindowId, float: Option<(f64, f64)>, from: Option<Point>) {
        self.open_as(id, float, from, Opening::default());
    }

    pub fn open_as(
        &mut self,
        id: WindowId,
        float: Option<(f64, f64)>,
        from: Option<Point>,
        how: Opening,
    ) {
        if self.windows.contains_key(&id) {
            return;
        }
        self.set_overview(false);
        let (area, screen) = (self.area(), self.screen);
        let float = float.map(|(w, h)| {
            let (w, h) = (w.min(area.w), h.min(area.h));
            let Some((x, y)) = how.at else {
                return Rect::new(
                    area.x + (area.w - w) / 2.0,
                    area.y + (area.h - h) / 2.0,
                    w,
                    h,
                );
            };
            let within = |at: f64, room: f64| {
                let at = if at < 0.0 { room + at } else { at };
                at.min(room).max(0.0)
            };
            let (x, y) = (within(x, screen.w - w), within(y, screen.h - h));
            Rect::new(screen.x + x, screen.y + y, w, h)
        });
        let workspace = &self.workspaces[self.active];
        let (ws, focus) = (workspace.id, workspace.focused());
        let mut tree = workspace.tree.clone();
        if float.is_none() {
            self.place_new(&mut tree, id, focus);
        }
        let workspace = &mut self.workspaces[self.active];
        workspace.tree = tree;
        // These can be above a full screen window, or leave it alone.
        if float.is_none() || how.beside.is_some() || !(how.quiet || how.pinned) {
            workspace.fullscreen = None;
        }
        if float.is_some() {
            workspace.floating.push(id);
        }
        // Behind the others until it is focused below.
        workspace.history.insert(0, id);
        self.windows.insert(
            id,
            Win {
                workspace: ws,
                motion: Motion::at(area),
                alpha: Spring::at(0.0, FRACTION),
                float,
                pseudo: false,
                quiet: how.quiet,
                pinned: how.pinned,
                beside: how.beside,
                loose: false,
                kept: None,
            },
        );
        self.focus(id);
        self.relayout();
        let strip = self.strip().filter(|(strip, ..)| *strip == id);
        let beyond = strip.map(|(_, beside, r)| self.beyond(beside, r));
        let win = self.windows.get_mut(&id).expect("just inserted");
        let target = win.motion.target();
        win.motion = Motion::at(match from {
            _ if beyond.is_some() => beyond.unwrap_or(target),
            Some(p) => {
                let (w, h) = (target.w * 0.12, target.h * 0.12);
                Rect::new(p.x - w / 2.0, p.y - h / 2.0, w, h)
            }
            None => target.scaled(0.88, 0.88),
        });
        win.motion.aim(target);
        win.alpha.target = 1.0;
        self.tidy();
    }

    pub fn close(&mut self, id: WindowId) {
        if !self.windows.contains_key(&id) {
            return;
        }
        if self.visible().iter().any(|p| p.id == id) {
            let strip = self.strip().filter(|(strip, ..)| *strip == id);
            self.loosen(id);
            let win = &self.windows[&id];
            let (mut motion, mut alpha) = (win.motion.clone(), win.alpha);
            motion.aim(match strip {
                Some((_, beside, _)) => self.beyond(beside, motion.now()),
                None => motion.now().scaled(0.8, 0.8),
            });
            alpha.target = 0.0;
            self.closing.push((id, motion, alpha));
        }
        self.detach(id);
        self.windows.remove(&id);
        if self.drag.is_some_and(|d| d.id == id) {
            self.drag = None;
            self.drop = None;
        }
        self.relayout();
        self.tidy();
    }

    /// Take a window out of the layout, wherever it is.
    fn detach(&mut self, id: WindowId) {
        self.unstack(id);
        self.shelf.retain(|w| *w != id);
        self.pips.retain(|(w, _)| *w != id);
        self.last = self.last.filter(|l| *l != id);
        for w in &mut self.workspaces {
            w.tree = w.tree.take().and_then(|t| t.without(id));
            w.floating.retain(|f| *f != id);
            w.history.retain(|f| *f != id);
            w.fullscreen = w.fullscreen.filter(|f| *f != id);
        }
    }

    pub fn focus(&mut self, id: WindowId) {
        let Some(win) = self.windows.get(&id).filter(|w| !w.quiet) else {
            return;
        };
        let index = self.index_of(win.workspace);
        if !self.workspaces[index].history.contains(&id) {
            return;
        }
        if self.hidden(id) {
            self.activate(id);
        }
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

    // Stacks

    /// Bring a tab to the front of its stack.
    fn activate(&mut self, id: WindowId) {
        let Some(stack) = self.stack_of(id) else {
            return;
        };
        let stack = &mut self.stacks[stack];
        let old = std::mem::replace(&mut stack.active, id);
        if old == id {
            return;
        }
        for w in &mut self.workspaces {
            if let Some(tree) = &mut w.tree {
                tree.swap(old, id);
            }
            for f in &mut w.floating {
                if *f == old {
                    *f = id;
                }
            }
            w.fullscreen = w.fullscreen.map(|f| if f == old { id } else { f });
        }
        let Some(before) = self.windows.get_mut(&old) else {
            return;
        };
        let (motion, float, pseudo) = (
            before.motion.clone(),
            before.float.take(),
            std::mem::take(&mut before.pseudo),
        );
        if let Some(win) = self.windows.get_mut(&id) {
            // Exactly where the old one was. The tabs follow the window, so
            // sliding it in would shake them.
            win.motion = motion;
            win.float = float;
            win.pseudo = pseudo;
        }
        self.relayout();
    }

    /// Take a window out of its stack, leaving it without a place.
    fn unstack(&mut self, id: WindowId) {
        let Some(at) = self.stack_of(id) else {
            return;
        };
        let members = &self.stacks[at].members;
        if self.stacks[at].active == id
            && let Some(i) = members.iter().position(|m| *m == id)
        {
            let next = members.get(i + 1).unwrap_or(&members[i.saturating_sub(1)]);
            self.activate(*next);
        }
        self.stacks[at].members.retain(|m| *m != id);
        if self.stacks[at].members.len() < 2 {
            self.stacks.remove(at);
        }
    }

    /// Put a window, and any stacked with it, in the same tile as `at`.
    fn join(&mut self, id: WindowId, at: WindowId) {
        let moving = self.members(id);
        if moving.contains(&at) || !self.windows.contains_key(&at) {
            return;
        }
        for id in &moving {
            self.detach(*id);
        }
        let index = self.index_of(self.windows[&at].workspace);
        for id in &moving {
            self.settle_in(*id, index);
            if let Some(win) = self.windows.get_mut(id) {
                win.float = None;
                win.pseudo = false;
            }
        }
        self.workspaces[index].history.extend(&moving);
        let stack = self.stack_of(at).unwrap_or_else(|| {
            self.stacks.push(Stack {
                members: vec![at],
                active: at,
            });
            self.stacks.len() - 1
        });
        self.stacks[stack].members.extend(&moving);
        // Arrive from where it was dropped, not from the tile it joins.
        let motion = self.windows[&id].motion.clone();
        self.focus(id);
        if let Some(win) = self.windows.get_mut(&id) {
            win.motion = motion;
        }
        self.relayout();
    }

    /// The tabs above a window, if it is stacked and shows them.
    pub fn tabs(&self, id: WindowId) -> Option<Tabs> {
        let stack = &self.stacks[self.stack_of(id)?];
        if stack.active != id || self.is_fullscreen(id) || self.drag.is_some_and(|d| d.id == id) {
            return None;
        }
        let win = &self.windows[&id];
        let pose = self.pose(self.index_of(win.workspace));
        let r = win.motion.now();
        let (tab_h, tab_room, gap) = (
            self.look.theme.tab_height,
            self.look.theme.tab_room,
            self.look.theme.space_tight,
        );
        let (n, gap) = (stack.members.len() as f64, gap);
        let w = (r.w - gap * (n - 1.0)) / n;
        let tab = |(i, id): (usize, &WindowId)| {
            let at = Rect::new(r.x + i as f64 * (w + gap), r.y - tab_room, w, tab_h);
            (*id, pose.apply(at))
        };
        Some(Tabs {
            tabs: stack.members.iter().enumerate().map(tab).collect(),
            active: id,
            scale: pose.scale,
        })
    }

    /// The tab under a point.
    pub fn tab_at(&self, p: Point) -> Option<WindowId> {
        self.visible()
            .iter()
            .filter_map(|placed| self.tabs(placed.id))
            .flat_map(|t| t.tabs)
            .find(|(_, r)| r.contains(p))
            .map(|(id, _)| id)
    }

    // The bar's shelf, and picture in picture

    fn put_away(&mut self, id: WindowId) {
        self.loosen(id);
        let keep = self.app_size(id).map(|r| (r.w, r.h));
        self.detach(id);
        self.shelf.push(id);
        if let Some(win) = self.windows.get_mut(&id) {
            win.kept = win.kept.or(keep);
            win.alpha.target = 0.0;
        }
        self.relayout();
        self.tidy();
    }

    fn shrink(&mut self, id: WindowId) {
        self.loosen(id);
        let keep = self.app_size(id).map(|r| (r.w, r.h));
        self.detach(id);
        let corner = Corner {
            right: true,
            bottom: true,
        };
        self.pips.push((id, corner));
        if let Some(win) = self.windows.get_mut(&id) {
            win.kept = win.kept.or(keep);
        }
        self.relayout();
        self.tidy();
    }

    /// Bring a window back from the bar or a corner, to this workspace.
    fn bring_back(&mut self, id: WindowId) {
        self.set_overview(false);
        self.detach(id);
        self.settle_in(id, self.active);
        self.insert_at(id, self.active);
        self.focus(id);
    }

    pub fn is_pip(&self, id: WindowId) -> bool {
        self.pips.iter().any(|(w, _)| *w == id)
    }

    pub fn shelf(&self) -> &[WindowId] {
        &self.shelf
    }

    pub fn pips(&self) -> &[(WindowId, Corner)] {
        &self.pips
    }

    /// Give a window that is in no layout a place on a workspace.
    fn insert_at(&mut self, id: WindowId, index: usize) {
        let mut tree = self.workspaces[index].tree.clone();
        let float = self.is_floating(id);
        if !float {
            let focus = self.workspaces[index].focused();
            self.place_new(&mut tree, id, focus);
        }
        let workspace = &mut self.workspaces[index];
        workspace.tree = tree;
        workspace.fullscreen = None;
        if float {
            workspace.floating.push(id);
        }
        workspace.history.push(id);
    }

    // Saving and restoring

    /// How this workspace is arranged, and the window in each slot.
    pub fn save(&self) -> Option<(Vec<WindowId>, Layout)> {
        self.save_one(&self.workspaces[self.active])
    }

    /// The same for every workspace with windows, whether it is shown, and its
    /// name.
    pub fn save_all(&self) -> Vec<(bool, Vec<WindowId>, Layout, Option<String>)> {
        let shown = self.workspaces[self.active].id;
        let all = self.workspaces.iter();
        all.filter_map(|w| {
            let (ids, layout) = self.save_one(w)?;
            Some((w.id == shown, ids, layout, w.name.clone()))
        })
        .collect()
    }

    /// Make workspaces for windows that are about to open, and return their
    /// lasting ids. They stay while empty, until [`Self::stop_expecting`].
    pub fn expect(&mut self, count: usize) -> Vec<u64> {
        let first = self.workspaces.len() - 1;
        let ids: Vec<u64> = (0..count as u64).map(|n| self.next_workspace + n).collect();
        self.next_workspace += count as u64;
        for (n, id) in ids.iter().enumerate() {
            let mut workspace = Workspace::new(*id);
            workspace.expected = true;
            self.workspaces.insert(first + n, workspace);
        }
        if self.active >= first {
            self.active += count;
        }
        self.view.snap(self.active as f64);
        ids
    }

    /// Name a workspace by its lasting id.
    pub fn give_name(&mut self, workspace: u64, name: Option<String>) {
        if let Some(w) = self.workspaces.iter_mut().find(|w| w.id == workspace) {
            w.name = name;
        }
        self.order_places();
        self.tidy();
    }

    pub fn drop_name(&mut self, name: &str) {
        if let Some(index) = self.named(name) {
            self.workspaces[index].name = None;
            self.tidy();
        }
    }

    pub fn has_name(&self, name: &str) -> bool {
        self.named(name).is_some()
    }

    fn named(&self, name: &str) -> Option<usize> {
        let same = |w: &Workspace| w.name.as_deref() == Some(name);
        self.workspaces.iter().position(same)
    }

    /// Every name, with the monitor the workspace goes back to if it is only
    /// staying here.
    pub fn names(&self) -> Vec<(String, Option<String>)> {
        let all = self.workspaces.iter();
        all.filter_map(|w| Some((w.name.clone()?, w.home.clone())))
            .collect()
    }

    /// Make an empty workspace with a name, before the spare one at the end.
    pub fn add_named(&mut self, name: String, home: Option<String>) {
        let id = self.expect(1)[0];
        if let Some(w) = self.workspaces.iter_mut().find(|w| w.id == id) {
            (w.expected, w.name, w.home) = (false, Some(name), home);
        }
        self.order_places();
        self.relayout();
    }

    /// The workspaces that rules send windows to. They come first, in this
    /// order, and are only there while they are used.
    pub fn set_places(&mut self, names: &[String]) {
        names.clone_into(&mut self.places);
        self.order_places();
        self.tidy();
    }

    fn order_places(&mut self) {
        let last = self.places.len();
        let order: Vec<usize> = self
            .workspaces
            .iter()
            .map(|w| self.place_of(w).unwrap_or(last))
            .collect();
        if order.is_sorted() {
            return;
        }
        self.drag_end();
        let shown = self.shown();
        let mut all: Vec<_> = order.into_iter().zip(self.workspaces.drain(..)).collect();
        all.sort_by_key(|(place, _)| *place);
        self.workspaces = all.into_iter().map(|(_, w)| w).collect();
        self.active = self.index_of(shown);
        self.view.snap(self.active as f64);
        self.relayout();
    }

    /// Start on the first workspace instead of the spare one.
    pub fn show_first(&mut self) {
        if self.is_blank(&self.workspaces[self.active]) {
            self.show_at_once(self.workspaces[0].id);
        }
    }

    pub fn stop_expecting(&mut self) {
        for w in &mut self.workspaces {
            w.expected = false;
        }
        self.tidy();
    }

    /// Show a workspace at once, by its lasting id.
    pub fn show_at_once(&mut self, workspace: u64) {
        if let Some(index) = self.workspaces.iter().position(|w| w.id == workspace) {
            self.active = index;
            self.view.snap(index as f64);
            self.relayout();
        }
    }

    pub fn shown(&self) -> u64 {
        self.workspaces[self.active].id
    }

    fn save_one(&self, w: &Workspace) -> Option<(Vec<WindowId>, Layout)> {
        let ids = w.history.clone();
        let slot = |id: WindowId| ids.iter().position(|i| *i == id).unwrap_or(0);
        let tile = |id: WindowId| Shape::Tile {
            slots: self.members(id).into_iter().map(slot).collect(),
            front: slot(id),
        };
        let floating = w.floating.iter().filter_map(|id| {
            let place = self.windows.get(id)?.float?;
            Some((slot(*id), place))
        });
        let layout = Layout {
            tiles: w.tree.as_ref().map(|t| Shape::of(t, &tile)),
            floating: floating.collect(),
        };
        (!ids.is_empty()).then_some((ids, layout))
    }

    /// Show a workspace with nothing on it, and return its lasting id.
    pub fn empty_workspace(&mut self) -> u64 {
        self.drag_end();
        self.set_overview(false);
        let used = |id: &WindowId| !self.is_pinned(*id);
        if self.workspaces[self.active].history.iter().any(used) {
            self.tidy();
            // There is always an empty one at the end.
            self.show(self.workspaces.len() - 1);
        }
        self.workspaces[self.active].id
    }

    /// Arrange windows as in a saved layout. Slots without a window yet are
    /// left out, and other windows there are fitted in around the rest.
    pub fn fill(&mut self, workspace: u64, layout: &Layout, slots: &[Option<WindowId>]) {
        let Some(index) = self.workspaces.iter().position(|w| w.id == workspace) else {
            return;
        };
        self.drag_end();
        let mut slots = slots.to_vec();
        for i in 0..slots.len() {
            let known =
                slots[i].filter(|id| self.contains(*id) && !slots[..i].contains(&Some(*id)));
            slots[i] = known;
        }
        let mine: Vec<WindowId> = slots.iter().flatten().copied().collect();
        for id in &mine {
            self.detach(*id);
            self.settle_in(*id, index);
            if let Some(win) = self.windows.get_mut(id) {
                win.float = None;
                win.pseudo = false;
            }
        }
        let area = self.area();
        for (slot, place) in &layout.floating {
            let Some(id) = slots.get_mut(*slot).and_then(Option::take) else {
                continue;
            };
            let sound = [place.x, place.y, place.w, place.h]
                .iter()
                .all(|n| n.is_finite());
            let r = if sound { *place } else { area.scaled(0.6, 0.7) };
            let (w, h) = (
                r.w.clamp(120.0, area.w.max(120.0)),
                r.h.clamp(80.0, area.h.max(80.0)),
            );
            let x = r.x.min(area.x + area.w - w).max(area.x);
            let y = r.y.min(area.y + area.h - h).max(area.y);
            if let Some(win) = self.windows.get_mut(&id) {
                win.float = Some(Rect::new(x, y, w, h));
            }
            self.workspaces[index].floating.push(id);
        }
        let mut stacks = Vec::new();
        let mut tree = layout
            .tiles
            .as_ref()
            .and_then(|t| t.build(&mut slots, &mut stacks));
        let mut rest = Vec::new();
        if let Some(old) = self.workspaces[index].tree.take() {
            old.place(area, 0.0, &mut rest);
        }
        let rest = rest.into_iter().map(|(id, _)| id);
        for id in rest.chain(slots.into_iter().flatten()) {
            self.place_new(&mut tree, id, None);
        }
        self.stacks.extend(stacks);
        let w = &mut self.workspaces[index];
        w.tree = tree;
        w.fullscreen = None;
        w.history.extend(&mine);
        let front = mine.iter().rev().find(|id| !self.hidden(**id)).copied();
        if let Some(id) = front {
            self.focus(id);
        }
        self.relayout();
        self.tidy();
    }

    // Overview and gestures

    pub fn overview(&self) -> bool {
        self.over_open
    }

    /// Between or away from ordinary workspaces, so apps get no input.
    pub fn zoomed(&self) -> bool {
        self.over_open || self.revealing || self.over.value > 0.01
    }

    pub fn set_overview(&mut self, open: bool) {
        self.revealing = false;
        self.over_open = open;
        self.over.target = f64::from(u8::from(open));
    }

    /// Fingers moved sideways. Workspaces follow, and resist past the ends.
    pub fn swipe_by(&mut self, dx: f64) {
        if self.over_open {
            return;
        }
        let moved = self.swipe.unwrap_or(0.0) - dx;
        self.swipe = Some(moved);
        if moved != 0.0 {
            self.number_along(if moved < 0.0 { 1 } else { -1 });
        }
        let last = self.workspaces.len() - 1;
        let end = (self.active == 0 && moved > 0.0) || (self.active == last && moved < 0.0);
        let shown = if end { moved * 0.22 } else { moved };
        // Never past the next workspace: one swipe moves one.
        let turn = (shown / self.screen.w).clamp(-1.0, 1.0);
        self.view.snap(self.active as f64 - turn);
    }

    pub fn swipe_end(&mut self) {
        let Some(moved) = self.swipe.take() else {
            return;
        };
        let turn = moved / self.screen.w;
        let last = self.workspaces.len() - 1;
        let to = match turn {
            t if t < -0.16 => (self.active + 1).min(last),
            t if t > 0.16 => self.active.saturating_sub(1),
            _ => self.active,
        };
        self.view.target = self.active as f64;
        self.show(to);
    }

    /// Fingers moved up or down, by a fraction of the way to the overview.
    pub fn reveal_by(&mut self, amount: f64) {
        self.revealing = true;
        self.over.snap((self.over.value + amount).clamp(0.0, 1.0));
    }

    pub fn reveal_end(&mut self) {
        if self.revealing {
            let far = if self.over_open { 0.75 } else { 0.25 };
            self.set_overview(self.over.value > far);
        }
    }

    /// Move the highlight in the overview, without leaving it.
    pub fn browse(&mut self, direction: Direction) {
        let columns = (self.workspaces.len() as f64).sqrt().ceil() as usize;
        let last = self.workspaces.len() - 1;
        let to = match direction {
            Direction::Left => self.active.saturating_sub(1),
            Direction::Right => (self.active + 1).min(last),
            Direction::Up => self.active.checked_sub(columns).unwrap_or(self.active),
            Direction::Down => Some(self.active + columns)
                .filter(|n| *n <= last)
                .unwrap_or(self.active),
        };
        self.show(to);
    }

    /// The workspace drawn at a point in the overview, counting from 1.
    pub fn workspace_at(&self, p: Point) -> Option<usize> {
        self.index_at(p).map(|index| self.number_of(index))
    }

    fn index_at(&self, p: Point) -> Option<usize> {
        (0..self.workspaces.len()).find(|i| self.pose(*i).apply(self.screen).contains(p))
    }

    /// The windows on a workspace, front to back, drawn small inside `into`.
    /// Those already on screen are left out.
    pub fn miniature(&self, number: usize, into: Rect) -> Vec<Placed> {
        let Some(w) = self.numbered(number).map(|i| &self.workspaces[i]) else {
            return Vec::new();
        };
        let scale = (into.w / self.screen.w).min(into.h / self.screen.h);
        let pose = Pose {
            scale,
            x: into.x - self.screen.x * scale,
            y: into.y - self.screen.y * scale,
        };
        let shown = self.visible();
        let mut order: Vec<WindowId> = Vec::new();
        order.extend(w.fullscreen);
        order.extend(w.floating.iter().rev());
        order.extend(&w.history);
        let mut out: Vec<Placed> = Vec::new();
        for id in order {
            let win = &self.windows[&id];
            let twice = |p: &Placed| p.id == id;
            if win.loose || self.hidden(id) || out.iter().any(twice) || shown.iter().any(twice) {
                continue;
            }
            out.push(Placed {
                id,
                rect: pose.apply(win.motion.target()),
                alpha: 1.0,
                focused: self.focused_on(w) == Some(id),
                fullscreen: false,
                moving: false,
                lifted: false,
                scale,
                picture: true,
                closed: false,
            });
        }
        out
    }

    pub fn plates(&self) -> Vec<Plate> {
        if self.over.value == 0.0 {
            return Vec::new();
        }
        let hot = self
            .drag
            .and_then(|d| self.index_at(d.pointer))
            .unwrap_or(self.active);
        self.workspaces
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let pose = self.pose(i);
                Plate {
                    number: self.number_of(i),
                    rect: pose.apply(self.screen),
                    scale: pose.scale,
                    alpha: self.over.value.clamp(0.0, 1.0) as f32,
                    lit: i == hot,
                    name: w.name.clone(),
                    windows: w.history.clone(),
                }
            })
            .collect()
    }

    fn show(&mut self, index: usize) {
        if index == self.active {
            return;
        }
        self.last = self.focused().or(self.last);
        self.active = index;
        self.view.target = index as f64;
        self.gather();
    }

    /// Workspaces appear as needed: there is always one empty one at the end,
    /// and empty ones elsewhere go away once they are out of sight.
    fn tidy(&mut self) {
        if self.workspaces.last().is_none_or(|w| !self.is_blank(w)) {
            self.workspaces.push(Workspace::new(self.next_workspace));
            self.next_workspace += 1;
        }
        let busy = self.drag.is_some() || self.swipe.is_some() || self.revealing;
        // Workspaces must not renumber themselves while they are being looked at.
        if busy || !self.view.settled() || self.over_open || !self.over.settled() {
            return;
        }
        let mut index = 0;
        while index + 1 < self.workspaces.len() {
            let w = &self.workspaces[index];
            if index != self.active && self.is_spare(w) && !w.expected {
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
        self.gather();
        if let Some((id, _, place)) = self.strip()
            && let Some(win) = self.windows.get_mut(&id)
        {
            win.float = Some(place);
        }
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
            let tab_room = self.look.theme.tab_room;
            for (id, rect) in &mut targets[start..] {
                if self.stack_of(*id).is_some() {
                    rect.y += tab_room;
                    rect.h = (rect.h - tab_room).max(1.0);
                }
            }
            if let Some(id) = w.fullscreen {
                targets.retain(|(other, _)| *other != id);
                targets.push((id, screen));
            }
        }
        // Tabs behind the front one stay the same size, ready to show.
        for stack in &self.stacks {
            let front = targets.iter().find(|(id, _)| *id == stack.active).copied();
            if let Some((_, rect)) = front {
                let behind = stack.members.iter().filter(|m| **m != stack.active);
                targets.extend(behind.map(|id| (*id, rect)));
            }
        }
        for id in &self.shelf {
            let (w, h) = self.windows[id].kept.unwrap_or((100.0, 100.0));
            let at = self.shelf_at;
            let (w, h) = (w * 0.05, h * 0.05);
            targets.push((*id, Rect::new(at.x - w / 2.0, at.y - h / 2.0, w, h)));
        }
        let mut stacked = [[0.0; 2]; 2];
        for (id, corner) in &self.pips {
            let (w, h) = self.windows[id].kept.unwrap_or(PIP_SIZE);
            let k = (PIP_SIZE.0 / w).min(PIP_SIZE.1 / h);
            let (w, h) = (w * k, h * k);
            let used = &mut stacked[usize::from(corner.right)][usize::from(corner.bottom)];
            let x = if corner.right {
                screen.w - self.reserved[1] - w - 20.0
            } else {
                self.reserved[3] + 20.0
            };
            let y = if corner.bottom {
                screen.h - self.reserved[2] - h - 20.0 - *used
            } else {
                self.reserved[0] + 20.0 + *used
            };
            *used += h + 12.0;
            targets.push((*id, Rect::new(x, y, w, h)));
        }
        if let Some(d) = self.drag {
            targets.retain(|(id, _)| *id != d.id);
            let rect = d.rect();
            // Shrink towards the pointer when it is about to go in the bar.
            let k = if self.to_bar(&d) { 0.45 } else { 1.0 };
            targets.push((
                d.id,
                Rect::new(
                    d.pointer.x + (rect.x - d.pointer.x) * k,
                    d.pointer.y + (rect.y - d.pointer.y) * k,
                    rect.w * k,
                    rect.h * k,
                ),
            ));
        }
        for (id, rect) in targets {
            if let Some(win) = self.windows.get_mut(&id) {
                win.motion.aim(rect.rounded());
            }
        }
    }

    pub fn animating(&self) -> bool {
        !self.view.settled()
            || !self.over.settled()
            || !self.closing.is_empty()
            || self
                .preview
                .as_ref()
                .is_some_and(|(m, a, _)| m.moving() || !a.settled())
            || self
                .windows
                .values()
                .any(|w| w.motion.moving() || !w.alpha.settled())
    }

    /// Advance every animation. Returns true while something is still moving.
    pub fn step(&mut self, dt: f64) -> bool {
        let spring = self.look.spring;
        self.view.step(spring, dt);
        self.over.step(spring, dt);
        if let Some((motion, alpha, _)) = &mut self.preview {
            for s in motion.all() {
                s.step(spring, dt);
            }
            alpha.step(spring, dt);
            if alpha.settled() && alpha.value == 0.0 {
                self.preview = None;
            }
        }
        for win in self.windows.values_mut() {
            for s in win.motion.all() {
                s.step(spring, dt);
            }
            win.alpha.step(spring, dt);
        }
        for (_, motion, alpha) in &mut self.closing {
            for s in motion.all() {
                s.step(spring, dt);
            }
            alpha.step(spring, dt);
        }
        self.closing.retain(|(_, _, alpha)| alpha.value > 0.004);
        self.tidy();
        self.animating()
    }

    /// Every window on screen, front to back.
    pub fn visible(&self) -> Vec<Placed> {
        let focused = self.focused();
        let mut out = Vec::new();
        let dragged = self.drag.map(|d| d.id);
        // Corner pictures stay out of the way of the overview.
        let aside = 1.0 - self.over.value.clamp(0.0, 1.0);
        let loose = dragged
            .into_iter()
            .chain(self.shelf.iter().rev().copied())
            .chain(self.pips.iter().rev().map(|(id, _)| *id));
        for id in loose {
            let win = &self.windows[&id];
            let is_drag = dragged == Some(id);
            if (is_drag && !win.loose) || out.iter().any(|p: &Placed| p.id == id) {
                continue;
            }
            let fade = if is_drag { 1.0 } else { aside };
            let alpha = (win.alpha.value.clamp(0.0, 1.0) * fade) as f32;
            if alpha > 0.0 {
                out.push(Placed {
                    id,
                    rect: win.motion.now(),
                    alpha,
                    focused: focused == Some(id),
                    fullscreen: false,
                    moving: win.motion.moving(),
                    lifted: true,
                    scale: 1.0,
                    picture: true,
                    closed: false,
                });
            }
        }
        for (id, motion, alpha) in self.closing.iter().rev() {
            out.push(Placed {
                id: *id,
                rect: motion.now(),
                alpha: alpha.value.clamp(0.0, 1.0) as f32,
                focused: false,
                fullscreen: false,
                moving: true,
                lifted: false,
                scale: 1.0,
                picture: true,
                closed: true,
            });
        }
        for (index, w) in self.workspaces.iter().enumerate() {
            let mut order: Vec<WindowId> = Vec::new();
            // A strip is beside the windows, not above them, so a full screen
            // one covers it.
            let pinned = |id: &&WindowId| {
                w.fullscreen != Some(**id) && self.is_pinned(**id) && !self.is_strip(**id)
            };
            order.extend(w.floating.iter().rev().filter(pinned));
            order.extend(w.fullscreen);
            order.extend(w.floating.iter().rev());
            // Tiles keep a fixed order, because reordering them means drawing
            // them all again. The focused one goes on top only while it moves.
            let mut tiles = w.history.clone();
            tiles.sort_by_key(|id| {
                let on_top = self.focused_on(w) == Some(*id) && self.windows[id].motion.moving();
                std::cmp::Reverse((on_top, *id))
            });
            order.extend(tiles);
            let mut seen = Vec::with_capacity(order.len());
            for id in order {
                let win = &self.windows[&id];
                if seen.contains(&id) || win.loose || self.hidden(id) {
                    continue;
                }
                seen.push(id);
                let pose = self.pose_of(id, index);
                let rect = pose.apply(win.motion.now());
                if rect.overlaps(&self.screen) {
                    out.push(Placed {
                        id,
                        rect,
                        alpha: win.alpha.value.clamp(0.0, 1.0) as f32,
                        focused: focused == Some(id),
                        fullscreen: w.fullscreen == Some(id) && pose.scale == 1.0,
                        moving: win.motion.moving(),
                        lifted: win.float.is_some(),
                        scale: pose.scale,
                        picture: pose.scale != 1.0,
                        closed: false,
                    });
                }
            }
        }
        out
    }

    /// Where the dragged window will land, while it is over somewhere.
    pub fn preview(&self) -> Option<Preview> {
        let (motion, alpha, stack) = self.preview.as_ref()?;
        Some(Preview {
            rect: motion.now(),
            scale: if self.over_open {
                self.pose(self.active).scale
            } else {
                1.0
            },
            alpha: alpha.value.clamp(0.0, 1.0) as f32,
            stack: *stack,
        })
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
            .filter(|id| !self.hidden(**id) && self.takes_focus(**id))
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

    fn resolve(&self, workspace: &WorkspaceRef) -> Result<usize, String> {
        let last = self.workspaces.len() - 1;
        Ok(match workspace {
            WorkspaceRef::Number(n) => match self.numbered(*n as usize) {
                Some(index) => index,
                None if *n as usize > self.places.len() => last,
                None => return Err(format!("workspace {n} is not in use")),
            },
            // Made first, if need be, by `number_along`.
            WorkspaceRef::Relative(n) => self.active.saturating_add_signed(*n as isize).min(last),
            WorkspaceRef::Named(name) => self
                .named(name)
                .ok_or_else(|| format!("no workspace is called \"{name}\""))?,
        })
    }

    /// Carry out a window action. An error says why nothing happened.
    pub fn apply(&mut self, action: &Action) -> Result<(), String> {
        // A window in the hand has no place in the layout to act on.
        self.drag_end();
        let focused = || self.focused().ok_or("no window is focused");
        match action {
            Action::Focus {
                workspace: Some(to),
                direction: None,
            } => {
                let to = match to {
                    WorkspaceRef::Relative(by) => self.number_along(*by),
                    _ => self.resolve(to)?,
                };
                self.set_overview(false);
                self.show(to);
            }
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
                let to = match workspace {
                    WorkspaceRef::Relative(by) => self.number_along(*by),
                    _ => self.resolve(workspace)?,
                };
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
            Action::Pin => {
                let id = focused()?;
                let pin = !self.is_pinned(id);
                if pin && self.stack_of(id).is_some() {
                    self.detach(id);
                    self.insert_at(id, self.active);
                }
                if pin && !self.is_floating(id) {
                    self.toggle_float(id);
                }
                if let Some(win) = self.windows.get_mut(&id) {
                    win.pinned = pin;
                }
                self.focus(id);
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
            Action::Overview => {
                self.set_overview(!self.over_open);
            }
            Action::Tuck => match (self.focused(), self.shelf.last()) {
                (Some(id), _) => self.put_away(id),
                (None, Some(id)) => self.bring_back(*id),
                (None, None) => return Err("no window to put away or bring back".into()),
            },
            Action::Pip => match (self.pips.last(), self.focused()) {
                (Some((id, _)), _) => self.bring_back(*id),
                (None, Some(id)) => self.shrink(id),
                (None, None) => return Err("no window is focused".into()),
            },
            Action::Stack => {
                let id = focused()?;
                if self.stack_of(id).is_some() {
                    let index = self.index_of(self.windows[&id].workspace);
                    self.detach(id);
                    self.insert_at(id, index);
                    self.focus(id);
                } else {
                    let to = [
                        Direction::Right,
                        Direction::Left,
                        Direction::Down,
                        Direction::Up,
                    ]
                    .into_iter()
                    .find_map(|d| self.neighbour(d))
                    .ok_or("no window to stack with")?;
                    self.join(id, to);
                }
            }
            Action::StackNext { back } => {
                let id = focused()?;
                let members = self.members(id);
                let at = members.iter().position(|m| *m == id).unwrap_or(0);
                let step = if *back { members.len() - 1 } else { 1 };
                if members.len() < 2 {
                    return Err("that window is not in a stack".into());
                }
                self.focus(members[(at + step) % members.len()]);
            }
            Action::Show { window } => {
                let win = self.windows.get(window).ok_or("no such window")?;
                if self.shelf.contains(window) || self.is_pip(*window) {
                    self.bring_back(*window);
                } else {
                    let index = self.index_of(win.workspace);
                    self.set_overview(false);
                    self.show(index);
                    self.focus(*window);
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
            Action::Exec { .. }
            | Action::Close
            | Action::Exit
            | Action::NameWorkspace { .. }
            | Action::Lock
            | Action::Keyboard
            | Action::Panel { .. }
            | Action::Scene { .. }
            | Action::Call(_) => {
                return Err("not a layout action".into());
            }
        }
        self.relayout();
        self.tidy();
        Ok(())
    }

    /// Send a window, with its stack, to another workspace and follow it there.
    fn send(&mut self, id: WindowId, to: usize) {
        let members = self.members(id);
        self.send_only(&members, id, to);
        self.show(to);
        self.focus(id);
    }

    /// Put a window on another workspace without going there.
    pub fn send_unseen(&mut self, id: WindowId, to: &WorkspaceRef) -> Result<(), String> {
        let to = self.resolve(to)?;
        if self.windows.contains_key(&id) && self.index_of(self.windows[&id].workspace) != to {
            let members = self.members(id);
            self.send_only(&members, id, to);
            self.relayout();
            self.tidy();
        }
        Ok(())
    }

    fn send_only(&mut self, members: &[WindowId], id: WindowId, to: usize) {
        let stack = self.stack_of(id).map(|i| self.stacks.remove(i));
        for id in members {
            self.detach(*id);
            self.settle_in(*id, to);
        }
        self.insert_at(id, to);
        let others = members.iter().filter(|m| **m != id);
        self.workspaces[to].history.splice(0..0, others.copied());
        self.stacks.extend(stack);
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

    /// Drag an edge or corner of a window. `left` and `top` say which.
    pub fn resize_edge(&mut self, id: WindowId, dx: f64, dy: f64, left: bool, top: bool) {
        let Some(float) = self.windows.get_mut(&id).and_then(|w| w.float.as_mut()) else {
            return self.resize(id, dx, dy);
        };
        let before = *float;
        self.resize(id, if left { -dx } else { dx }, if top { -dy } else { dy });
        if let Some(float) = self.windows.get_mut(&id).and_then(|w| w.float.as_mut()) {
            if left {
                float.x += before.w - float.w;
            }
            if top {
                float.y += before.h - float.h;
            }
        }
        self.relayout();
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
        self.drag_end();
        if !self.windows.contains_key(&id) {
            return;
        }
        self.loosen(id);
        let win = &self.windows[&id];
        let now = win.motion.now();
        let was_float = win.float.is_some();
        let pip = self.is_pip(id);
        let shrink = if was_float || pip || self.over_open {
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
        if !pip {
            let (index, size) = (self.index_of(win.workspace), self.app_size(id));
            if self.stack_of(id).is_some() {
                self.unstack(id);
            }
            let w = &mut self.workspaces[index];
            w.tree = w.tree.take().and_then(|t| t.without(id));
            w.fullscreen = None;
            if let Some(win) = self.windows.get_mut(&id) {
                win.kept = size.map(|r| (r.w, r.h));
            }
        }
        self.relayout();
    }

    pub fn dragging(&self) -> Option<WindowId> {
        self.drag.map(|d| d.id)
    }

    pub fn drag_move(&mut self, pointer: Point) {
        let Some(mut d) = self.drag else {
            return;
        };
        d.pointer = pointer;
        self.drag = Some(d);
        let to_bar = self.to_bar(&d);
        if let Some(win) = self.windows.get_mut(&d.id) {
            win.alpha.target = if to_bar { 0.75 } else { 1.0 };
        }
        let drop = (!d.was_float && !to_bar && !self.is_pip(d.id))
            .then(|| self.drop_at(pointer))
            .flatten();
        self.drop = drop.map(|(_, drop, _)| drop);
        match (drop, &mut self.preview) {
            (Some((_, kind, rect)), slot) => {
                let (motion, alpha, stack) = slot
                    .get_or_insert_with(|| (Motion::at(rect), Spring::at(0.0, FRACTION), false));
                motion.aim(rect);
                alpha.target = 1.0;
                *stack = matches!(kind, Drop::Onto(_));
            }
            (None, Some((_, alpha, _))) => alpha.target = 0.0,
            (None, None) => {}
        }
        self.relayout();
    }

    /// How far something is from the edge of the screen that the bar is on.
    pub fn from_bar_edge(&self, p: Point) -> f64 {
        match self.look.bar_side {
            Side::Top => p.y,
            Side::Bottom => self.screen.h - p.y,
            Side::Left => p.x,
            Side::Right => self.screen.w - p.x,
        }
    }

    /// The middle of the bar, on this screen.
    pub fn bar_middle(&self) -> Point {
        let (s, half) = (self.screen, self.look.bar_depth() / 2.0);
        let (x, y) = match self.look.bar_side {
            Side::Top => (s.w / 2.0, half),
            Side::Bottom => (s.w / 2.0, s.h - half),
            Side::Left => (half, s.h / 2.0),
            Side::Right => (s.w - half, s.h / 2.0),
        };
        Point { x, y }
    }

    fn to_bar(&self, d: &Drag) -> bool {
        let from_edge = self.from_bar_edge(d.pointer);
        !self.over_open && !self.is_pip(d.id) && from_edge < self.look.bar_depth() + BAR_EDGE
    }

    /// What dropping at a point would do: the workspace, how, and the space
    /// on screen it would take.
    fn drop_at(&self, p: Point) -> Option<(usize, Drop, Rect)> {
        let index = if self.over_open {
            self.index_at(p)?
        } else {
            self.active
        };
        let pose = self.pose(index);
        let at = pose.undo(p);
        let mut rects = Vec::new();
        self.workspaces[index]
            .tree
            .as_ref()?
            .place(self.area(), self.gap(), &mut rects);
        let (id, r) = rects.into_iter().find(|(_, r)| r.contains(at))?;
        let u = (at.x - r.x) / r.w - 0.5;
        let v = (at.y - r.y) / r.h - 0.5;
        if u.abs().max(v.abs()) < 0.2 {
            return Some((index, Drop::Onto(id), pose.apply(r)));
        }
        let (w, h) = (r.w / 2.0, r.h / 2.0);
        let (side, half) = match (u.abs() > v.abs(), u < 0.0, v < 0.0) {
            (true, true, _) => (Side::Left, Rect { w, ..r }),
            (true, false, _) => (Side::Right, Rect::new(r.x + w, r.y, w, r.h)),
            (false, _, true) => (Side::Top, Rect { h, ..r }),
            (false, _, false) => (Side::Bottom, Rect::new(r.x, r.y + h, r.w, h)),
        };
        Some((index, Drop::Beside(id, side), pose.apply(half)))
    }

    /// Let go: into the bar, a corner, a stack, or beside another window.
    pub fn drag_end(&mut self) {
        let Some(d) = self.drag.take() else {
            return;
        };
        self.drop = None;
        if let Some((_, alpha, _)) = &mut self.preview {
            alpha.target = 0.0;
        }
        if let Some((_, corner)) = self.pips.iter_mut().find(|(id, _)| *id == d.id) {
            corner.right = d.pointer.x > self.screen.w / 2.0;
            corner.bottom = d.pointer.y > self.screen.h / 2.0;
            self.relayout();
            return;
        }
        if self.to_bar(&d) {
            self.put_away(d.id);
            return;
        }
        let place = self.drop_at(d.pointer).filter(|_| !d.was_float);
        let index = if self.over_open {
            self.index_at(d.pointer)
                .unwrap_or_else(|| self.index_of(self.windows[&d.id].workspace))
        } else {
            self.active
        };
        if let Some((_, Drop::Onto(at), _)) = place {
            self.detach(d.id);
            self.workspaces[index].history.push(d.id);
            self.join(d.id, at);
        } else {
            if d.was_float {
                // Its middle stays put, whatever scale it was dropped at.
                let pose = self.pose(index);
                let r = d.rect();
                let at = pose.undo(Point { x: r.x, y: r.y });
                if let Some(win) = self.windows.get_mut(&d.id) {
                    let s = 1.0 / pose.scale;
                    win.float = Some(Rect::new(at.x, at.y, r.w * s, r.h * s));
                }
            }
            self.detach(d.id);
            self.settle_in(d.id, index);
            match place {
                Some((_, Drop::Beside(at, side), _)) => {
                    let w = &mut self.workspaces[index];
                    if let Some(tree) = &mut w.tree {
                        tree.insert(d.id, at, side);
                    }
                    w.history.push(d.id);
                }
                _ => self.insert_at(d.id, index),
            }
        }
        if self.over_open {
            self.show(index);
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
                number: self.number_of(index),
                name: w.name.clone(),
                active: index == self.active,
                windows: w
                    .history
                    .iter()
                    .map(|id| WindowState {
                        id: *id,
                        rect: self.windows[id].motion.target(),
                        floating: self.windows[id].float.is_some(),
                        fullscreen: w.fullscreen == Some(*id),
                        focused: index == self.active && self.focused_on(w) == Some(*id),
                        stack: self
                            .stack_of(*id)
                            .map(|i| self.stacks[i].members.clone())
                            .unwrap_or_default(),
                        hidden: self.hidden(*id),
                        pinned: self.is_pinned(*id),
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
            w.open(*id, None, None);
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
        w.open(C, None, None);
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
        w.open(B, None, None);
        assert_eq!(w.state().len(), 3);
        w.close(A);
        settle(&mut w);
        let state = w.state();
        assert_eq!(state.len(), 2, "the empty first workspace went away");
        assert!(state[0].active);
        assert_eq!(w.focused(), Some(B));
    }

    #[test]
    fn a_named_workspace_stays_and_is_found() {
        let named = |name: &str| Action::Focus {
            direction: None,
            workspace: Some(WorkspaceRef::Named(name.into())),
        };
        let mut w = world(&[A]);
        w.give_name(w.shown(), Some("mail".into()));
        w.apply(&go(2)).unwrap();
        w.open(B, None, None);
        w.close(A);
        settle(&mut w);
        let state = w.state();
        assert_eq!(state.len(), 3, "named, used, spare");
        assert_eq!(
            (state[0].name.as_deref(), state[0].windows.len()),
            (Some("mail"), 0)
        );
        w.apply(&Action::Move {
            workspace: WorkspaceRef::Named("mail".into()),
        })
        .unwrap();
        settle(&mut w);
        assert_eq!(w.state().len(), 2);
        w.apply(&go(2)).unwrap();
        settle(&mut w);
        w.apply(&named("mail")).unwrap();
        assert_eq!(w.focused(), Some(B));
        assert!(w.apply(&named("post")).is_err());
        // Without its name it goes away like any other.
        w.close(B);
        w.give_name(w.shown(), None);
        w.apply(&go(2)).unwrap();
        settle(&mut w);
        assert_eq!(w.state().len(), 1);
    }

    #[test]
    fn a_step_goes_one_number_even_past_closed_places() {
        let mut w = world(&[A]);
        w.set_places(&["Browsers", "Terminals", "Games"].map(String::from));
        w.add_named("Browsers".into(), None);
        w.apply(&go(1)).unwrap();
        settle(&mut w);
        let on = |w: &World| w.state().into_iter().find(|s| s.active).unwrap().number;
        let step = |by| Action::Focus {
            direction: None,
            workspace: Some(WorkspaceRef::Relative(by)),
        };
        for number in [2, 3, 4] {
            w.apply(&step(1)).unwrap();
            settle(&mut w);
            assert_eq!(on(&w), number);
        }
        w.apply(&step(-1)).unwrap();
        settle(&mut w);
        assert_eq!(on(&w), 3);
        // A swipe let go too early leaves nothing behind.
        w.add_named("Browsers".into(), None);
        w.apply(&go(1)).unwrap();
        settle(&mut w);
        let before = w.state().len();
        w.swipe_by(-20.0);
        w.swipe_end();
        settle(&mut w);
        assert_eq!((on(&w), w.state().len()), (1, before));
        // One that is on another screen is passed over.
        w.set_away(vec!["Terminals".into()]);
        w.apply(&step(1)).unwrap();
        settle(&mut w);
        assert_eq!(on(&w), 3);
    }

    #[test]
    fn places_keep_their_numbers_and_leave_when_empty() {
        let mut w = world(&[A]);
        w.set_places(&["Browsers", "Terminals", "Games"].map(String::from));
        let seen = |w: &World| -> Vec<(usize, Option<String>)> {
            w.state().into_iter().map(|s| (s.number, s.name)).collect()
        };
        assert_eq!(seen(&w), [(4, None), (5, None)]);
        for name in ["Games", "Browsers"] {
            w.add_named(name.into(), None);
        }
        assert_eq!(w.focused(), Some(A), "the user stays where they were");
        w.apply(&go(3)).unwrap();
        w.open(B, None, None);
        settle(&mut w);
        let games = (3, Some("Games".to_owned()));
        assert_eq!(seen(&w), [games.clone(), (4, None), (5, None)]);
        assert!(w.apply(&go(1)).is_err(), "it has to be made first");
        assert_eq!(w.miniature(3, Rect::new(0.0, 0.0, 192.0, 120.0)).len(), 0);
        w.apply(&go(4)).unwrap();
        settle(&mut w);
        assert_eq!(w.focused(), Some(A));
        assert_eq!(w.miniature(3, Rect::new(0.0, 0.0, 192.0, 120.0))[0].id, B);
        w.close(B);
        settle(&mut w);
        assert_eq!(
            seen(&w),
            [(4, None), (5, None)],
            "gone with its last window"
        );
    }

    #[test]
    fn a_named_workspace_goes_with_its_monitor() {
        let mut here = world(&[A]);
        let mut there = world(&[]);
        there.add_named("chat".into(), None);
        there.show_first();
        assert!(there.state()[0].active);
        here.unpack(there.pack_all(), Some("DP-1"));
        settle(&mut here);
        assert_eq!(here.names(), [("chat".into(), Some("DP-1".into()))]);
        let mut back = world(&[]);
        back.move_in(here.pack_for("DP-1"));
        settle(&mut back);
        assert_eq!(back.names(), [("chat".into(), None)]);
        assert!(!here.has_name("chat"));
        assert_eq!(back.state().len(), 2);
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

    fn act(w: &mut World, action: Action) {
        w.apply(&action).unwrap();
        settle(w);
    }

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[test]
    fn stacks_share_a_tile() {
        let mut w = world(&[A, B]);
        act(&mut w, Action::Stack);
        assert_eq!(w.visible().len(), 1);
        assert_eq!(w.target(A), w.target(B));
        assert_eq!(w.target(B), Some(Rect::new(10.0, 46.0, 1900.0, 1144.0)));
        let tabs = w.tabs(B).unwrap();
        assert_eq!(tabs.tabs.len(), 2);
        assert_eq!(w.tab_at(at(20.0, 20.0)), Some(tabs.tabs[0].0));
        act(&mut w, Action::StackNext { back: false });
        assert_eq!(w.focused(), Some(A));
        assert_eq!(w.visible()[0].id, A);
        act(
            &mut w,
            Action::Move {
                workspace: WorkspaceRef::Number(2),
            },
        );
        let state = w.state();
        let here = state.iter().find(|s| s.active).unwrap();
        assert_eq!(here.windows.len(), 2, "the whole stack moved");
        assert!(w.tabs(A).is_some());
        act(&mut w, Action::Stack);
        assert_eq!(w.visible().len(), 2);
        assert!(w.tabs(A).is_none() && w.tabs(B).is_none());
    }

    #[test]
    fn closing_the_front_tab_shows_the_next() {
        let mut w = world(&[A, B, C]);
        act(&mut w, Action::Stack);
        act(&mut w, Action::Stack);
        act(&mut w, Action::Stack);
        let front = w.focused().unwrap();
        w.close(front);
        settle(&mut w);
        let left: Vec<_> = [A, B, C].into_iter().filter(|i| *i != front).collect();
        for id in left {
            assert!(w.target(id).is_some());
            w.close(id);
        }
        settle(&mut w);
        assert!(w.visible().is_empty());
    }

    #[test]
    fn dropping_in_the_middle_stacks() {
        let mut w = world(&[A, B]);
        w.drag_start(A, at(100.0, 100.0));
        w.drag_move(at(960.0, 600.0));
        assert!(w.preview().unwrap().stack);
        w.drag_end();
        settle(&mut w);
        assert!(w.tabs(A).is_some());
        assert!(w.preview().is_none());
    }

    #[test]
    fn windows_wait_in_the_bar() {
        let mut w = world(&[A, B]);
        let size = w.app_size(B);
        act(&mut w, Action::Tuck);
        assert_eq!(w.shelf(), [B]);
        assert_eq!(w.visible().len(), 1);
        let kept = w.app_size(B).unwrap();
        assert_eq!((kept.w, kept.h), (size.unwrap().w, size.unwrap().h));
        act(&mut w, go(2));
        act(&mut w, Action::Tuck);
        assert!(w.shelf().is_empty());
        assert_eq!(w.focused(), Some(B));
        w.drag_start(B, at(300.0, 300.0));
        w.drag_move(at(900.0, 10.0));
        w.drag_end();
        settle(&mut w);
        assert_eq!(w.shelf(), [B], "thrown at the bar");
        w.close(B);
        assert!(w.shelf().is_empty());
    }

    #[test]
    fn pictures_stay_in_their_corner() {
        let mut w = world(&[A, B]);
        act(&mut w, Action::Pip);
        let r = w.target(B).unwrap();
        assert!(r.w <= 320.0 && r.h <= 230.0 && r.x > 1000.0 && r.y > 600.0);
        assert!(w.app_size(B).unwrap().w > 900.0, "the app is not resized");
        act(&mut w, go(2));
        assert_eq!(w.visible().len(), 1, "it follows to other workspaces");
        w.drag_start(B, at(r.x + 5.0, r.y + 5.0));
        w.drag_move(at(100.0, 100.0));
        w.drag_end();
        settle(&mut w);
        assert_eq!(
            (w.target(B).unwrap().x, w.target(B).unwrap().y),
            (20.0, 20.0)
        );
        act(&mut w, Action::Pip);
        assert_eq!(w.focused(), Some(B));
        assert_eq!(w.target(B).unwrap().w, 1900.0);
    }

    #[test]
    fn overview_shows_every_workspace() {
        let mut w = world(&[A, B]);
        act(
            &mut w,
            Action::Move {
                workspace: WorkspaceRef::Number(2),
            },
        );
        act(&mut w, Action::Overview);
        assert_eq!(w.visible().len(), 2);
        let plates = w.plates();
        assert_eq!(plates.len(), 3);
        for (i, a) in plates.iter().enumerate() {
            assert!(plates[i + 1..].iter().all(|b| !a.rect.overlaps(&b.rect)));
            assert!(a.rect.y > 0.0 && a.rect.y + a.rect.h < 1200.0);
        }
        let from = w
            .visible()
            .iter()
            .find(|p| p.id == B)
            .unwrap()
            .rect
            .centre();
        w.drag_start(B, from);
        w.drag_move(plates[2].rect.centre());
        w.drag_end();
        settle(&mut w);
        let state = w.state();
        assert_eq!(state[2].windows[0].id, B);
        act(&mut w, Action::Overview);
        assert_eq!(w.focused(), Some(B));
        assert_eq!(w.visible()[0].scale, 1.0);
    }

    #[test]
    fn swipes_follow_and_spring_back() {
        let mut w = world(&[A]);
        act(&mut w, go(2));
        w.open(B, None, None);
        settle(&mut w);
        let shown = |w: &World| w.state().iter().position(|s| s.active).unwrap();
        w.swipe_by(-100.0);
        assert!(w.visible().len() == 2, "both are partly on screen");
        w.swipe_end();
        settle(&mut w);
        assert_eq!(shown(&w), 1, "a small swipe springs back");
        w.swipe_by(-900.0);
        w.swipe_by(-5000.0);
        w.swipe_end();
        settle(&mut w);
        assert_eq!(shown(&w), 0, "a long one moves a single workspace");
        for _ in 0..10 {
            w.reveal_by(0.05);
        }
        w.reveal_end();
        assert!(w.overview());
        w.reveal_by(-0.4);
        w.reveal_end();
        settle(&mut w);
        assert!(!w.zoomed());
    }

    #[test]
    fn changing_tabs_moves_nothing() {
        let mut w = world(&[A, B]);
        act(&mut w, Action::Stack);
        settle(&mut w);
        let front = |w: &World| (w.visible()[0].id, w.visible()[0].rect);
        let (before, rect) = front(&w);
        act(&mut w, Action::StackNext { back: false });
        let (after, now) = front(&w);
        assert_ne!(before, after);
        assert_eq!(rect, now);
    }

    #[test]
    fn a_saved_layout_comes_back() {
        let mut w = world(&[A, B, C]);
        act(&mut w, Action::Stack);
        act(&mut w, Action::ResizeDir { x: 200.0, y: 0.0 });
        let (ids, layout) = w.save().unwrap();
        let before: Vec<_> = ids.iter().map(|id| w.target(*id)).collect();
        let text = serde_json::to_string(&layout).unwrap();
        let layout: Layout = serde_json::from_str(&text).unwrap();
        for id in ids {
            w.close(id);
        }
        settle(&mut w);
        let new = [WindowId(11), WindowId(12), WindowId(13)];
        let to = w.empty_workspace();
        for n in 1..=3 {
            w.open(new[n - 1], None, None);
            let slots: Vec<_> = (0..3).map(|i| (i < n).then(|| new[i])).collect();
            w.fill(to, &layout, &slots);
        }
        settle(&mut w);
        let after: Vec<_> = new.iter().map(|id| w.target(*id)).collect();
        assert_eq!(after, before);
        assert_eq!(w.visible().len(), 2, "two are still stacked");
    }

    #[test]
    fn a_pinned_window_is_on_every_workspace() {
        let mut w = world(&[A]);
        let how = Opening {
            pinned: true,
            at: Some((-20.0, 60.0)),
            ..Opening::default()
        };
        w.open_as(B, Some((300.0, 200.0)), None, how);
        settle(&mut w);
        let place = |w: &World| w.visible().iter().find(|p| p.id == B).unwrap().rect;
        let before = place(&w);
        assert_eq!((before.x, before.y), (1920.0 - 300.0 - 20.0, 60.0));
        w.apply(&go(2)).unwrap();
        w.step(0.02);
        assert_eq!(place(&w), before, "it stays while the workspace slides");
        settle(&mut w);
        assert_eq!((place(&w), w.state().len()), (before, 2));
        assert_eq!(w.focused(), Some(B), "nothing else is there");
        w.apply(&go(1)).unwrap();
        settle(&mut w);
        assert_eq!(w.focused(), Some(A), "the keyboard is for what lives there");
        w.apply(&Action::Fullscreen).unwrap();
        settle(&mut w);
        assert_eq!(w.visible()[0].id, B, "above a full screen window");
        assert!(w.is_covered());
        w.focus(B);
        w.apply(&Action::Pin).unwrap();
        w.apply(&go(2)).unwrap();
        settle(&mut w);
        assert!(w.visible().is_empty(), "let go of again");
    }

    fn beside(right: bool) -> Opening {
        Opening {
            pinned: true,
            beside: Some(Beside { right, shape: 0.45 }),
            ..Opening::default()
        }
    }

    #[test]
    fn a_strip_moves_the_others_over_and_gives_the_room_back() {
        for right in [true, false] {
            let mut w = world(&[A, B]);
            let before = [w.target(A).unwrap(), w.target(B).unwrap()];
            w.open_as(C, Some((1080.0, 2392.0)), None, beside(right));
            assert_eq!(w.focused(), Some(C));
            let place = |w: &World| w.visible().iter().find(|p| p.id == C).map(|p| p.rect);
            assert!(place(&w).is_none(), "it starts out of sight");
            settle(&mut w);
            let strip = place(&w).unwrap();
            assert_eq!((strip.y, strip.h), (10.0, 1180.0));
            assert!((strip.w / strip.h - 0.45).abs() < 0.01, "{strip:?}");
            assert_eq!(strip.x, if right { 1910.0 - strip.w } else { 10.0 });
            for id in [A, B] {
                let r = w.target(id).unwrap();
                assert!(!r.overlaps(&strip) && r.x >= 10.0 && r.x + r.w <= 1910.0);
            }
            w.apply(&go(2)).unwrap();
            settle(&mut w);
            assert_eq!(place(&w), Some(strip), "on every workspace");
            assert!(!w.next_size().overlaps(&strip));
            w.apply(&go(1)).unwrap();
            w.close(C);
            assert_eq!([w.target(A).unwrap(), w.target(B).unwrap()], before);
            w.step(0.03);
            let leaving = place(&w).unwrap();
            assert_eq!(leaving.h, strip.h, "it slides away, and does not shrink");
            assert_eq!(leaving.x > strip.x, right);
            settle(&mut w);
            assert!(place(&w).is_none());
        }
    }

    #[test]
    fn a_strip_yields_to_a_full_screen_window_and_the_bar() {
        let mut w = world(&[A]);
        w.open_as(B, Some((400.0, 800.0)), None, beside(true));
        w.focus(A);
        w.apply(&Action::Fullscreen).unwrap();
        settle(&mut w);
        assert_eq!(w.target(A), Some(w.screen));
        assert_eq!(w.visible()[0].id, A);
        w.apply(&Action::Fullscreen).unwrap();
        w.focus(B);
        w.apply(&Action::Tuck).unwrap();
        assert_eq!(w.target(A).unwrap().w, 1900.0, "no strip while it is away");
        w.apply(&Action::Show { window: B }).unwrap();
        settle(&mut w);
        assert!(w.target(A).unwrap().w < 1500.0);
        // Dropping it anywhere puts it back at the side.
        let strip = w.target(B).unwrap();
        w.drag_start(B, strip.centre());
        w.drag_move(at(400.0, 600.0));
        w.drag_end();
        settle(&mut w);
        assert_eq!(w.target(B), Some(strip));
    }

    #[test]
    fn a_pinned_window_goes_along_when_its_monitor_does() {
        let mut here = world(&[A]);
        let mut there = world(&[]);
        let how = Opening {
            pinned: true,
            ..Opening::default()
        };
        there.open_as(B, Some((300.0, 200.0)), None, how);
        here.unpack(there.pack_all(), Some("DP-1"));
        settle(&mut here);
        assert_eq!((here.state().len(), here.visible().len()), (2, 2));
        assert!(!there.contains(B));
    }

    #[test]
    fn some_windows_never_have_the_keyboard() {
        let mut w = world(&[A]);
        w.apply(&Action::Fullscreen).unwrap();
        let how = Opening {
            quiet: true,
            ..Opening::default()
        };
        w.open_as(B, Some((300.0, 200.0)), None, how);
        assert_eq!(w.focused(), Some(A));
        assert!(w.is_fullscreen(A), "and disturb nothing");
        w.focus(B);
        w.drag_start(B, Point { x: 960.0, y: 600.0 });
        w.drag_end();
        assert_eq!(w.focused(), Some(A));
        w.send_unseen(B, &WorkspaceRef::Number(2)).unwrap();
        settle(&mut w);
        assert!(w.state()[0].active && w.state()[1].windows.len() == 1);
        w.close(A);
        w.apply(&go(1)).unwrap();
        assert_eq!(w.focused(), None);
    }

    #[test]
    fn anything_in_any_order_keeps_the_layout_sound() {
        let mut w = world(&[]);
        let mut seed = 7u64;
        let mut roll = |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut next = 1;
        for step in 0..6000 {
            let p = at(roll(1920) as f64, roll(1200) as f64);
            let some = WindowId(1 + roll(next));
            let _ = match roll(27) {
                0 | 1 if w.windows.len() < 9 => {
                    w.open(
                        WindowId(next),
                        (roll(5) == 0).then_some((400.0, 300.0)),
                        None,
                    );
                    next += 1;
                    Ok(())
                }
                2 => {
                    w.close(some);
                    Ok(())
                }
                3 => w.apply(&go(1 + roll(5) as u32)),
                4 => w.apply(&Action::Move {
                    workspace: WorkspaceRef::Number(1 + roll(5) as u32),
                }),
                5 | 6 => w.apply(&Action::Stack),
                7 => w.apply(&Action::StackNext { back: roll(2) == 0 }),
                8 => w.apply(&Action::Tuck),
                9 => w.apply(&Action::Pip),
                10 => w.apply(&Action::Overview),
                11 => w.apply(&Action::Float),
                12 => w.apply(&Action::Fullscreen),
                13 => w.apply(&Action::Show { window: some }),
                14 => w.apply(&Action::FocusLast),
                15 | 16 if w.visible().iter().any(|p| p.id == some) => {
                    w.drag_start(some, p);
                    Ok(())
                }
                17 => {
                    w.drag_move(p);
                    Ok(())
                }
                18 => {
                    w.drag_end();
                    Ok(())
                }
                19 => {
                    w.swipe_by(p.x - 960.0);
                    w.swipe_end();
                    Ok(())
                }
                20 => w.apply(&Action::Pseudo),
                24 | 25 => w.apply(&Action::Pin),
                26 => {
                    let how = Opening {
                        quiet: roll(2) == 0,
                        pinned: roll(2) == 0,
                        at: Some((roll(99) as f64 - 50.0, roll(99) as f64)),
                        beside: (roll(3) == 0).then_some(Beside {
                            right: roll(2) == 0,
                            shape: 0.45,
                        }),
                    };
                    if w.windows.len() < 9 {
                        w.open_as(WindowId(next), Some((300.0, 200.0)), None, how);
                        next += 1;
                    }
                    Ok(())
                }
                21 => {
                    if let Some((ids, layout)) = w.save() {
                        let slots: Vec<_> = ids
                            .iter()
                            .map(|id| match roll(4) {
                                0 => None,
                                1 => Some(some),
                                _ => Some(*id),
                            })
                            .collect();
                        let to = w.empty_workspace();
                        w.fill(to, &layout, &slots);
                    }
                    Ok(())
                }
                _ => {
                    w.step(0.1);
                    Ok(())
                }
            };
            for p in w.visible() {
                assert!(p.closed || w.contains(p.id));
                assert!(p.rect.x.is_finite() && p.rect.w > 0.0, "step {step}");
            }
            // Every window is in exactly one place.
            let mut seen: Vec<_> = w.shelf.clone();
            seen.extend(w.pips.iter().map(|p| p.0));
            seen.extend(w.workspaces.iter().flat_map(|s| s.history.iter()));
            seen.sort();
            let all: Vec<_> = w.windows.keys().copied().collect();
            assert_eq!(seen, all, "step {step}");
            for s in &w.workspaces {
                let mut placed = Vec::new();
                if let Some(t) = &s.tree {
                    t.place(w.area(), 0.0, &mut placed);
                }
                let mut placed: Vec<_> = placed.into_iter().map(|p| p.0).collect();
                placed.extend(&s.floating);
                placed.extend(
                    w.drag
                        .map(|d| d.id)
                        .filter(|id| s.history.contains(id) && !placed.contains(id)),
                );
                placed.sort();
                let mut front: Vec<_> = s
                    .history
                    .iter()
                    .copied()
                    .filter(|i| !w.hidden(*i))
                    .collect();
                front.sort();
                assert_eq!(placed, front, "step {step}");
            }
            assert!(w.focused().is_none_or(|id| w.takes_focus(id)));
            for stack in &w.stacks {
                assert!(stack.members.len() > 1 && stack.members.contains(&stack.active));
            }
        }
        w.drag_end();
        w.set_overview(false);
        settle(&mut w);
    }

    #[test]
    fn an_idle_world_stays_still() {
        let mut w = world(&[A, B, C]);
        assert!(!w.animating());
        let before = w.visible();
        assert!(!w.step(5.0));
        assert_eq!(before, w.visible());
    }

    #[test]
    fn every_workspace_comes_back_in_any_order() {
        let mut old = world(&[A, B, C]);
        old.apply(&Action::Move {
            workspace: WorkspaceRef::Number(2),
        })
        .unwrap();
        settle(&mut old);
        let saved = old.save_all();
        assert_eq!(saved.len(), 2);

        let mut new = world(&[]);
        let spaces = new.expect(saved.len());
        let shown = saved.iter().position(|(shown, ..)| *shown).unwrap();
        new.show_at_once(spaces[shown]);
        settle(&mut new);
        let mut slots: Vec<Vec<Option<WindowId>>> = saved
            .iter()
            .map(|(_, ids, ..)| vec![None; ids.len()])
            .collect();
        for n in (0..saved.len()).rev() {
            for slot in 0..slots[n].len() {
                let id = saved[n].1[slot];
                new.open(id, None, None);
                slots[n][slot] = Some(id);
                new.fill(spaces[n], &saved[n].2, &slots[n]);
                new.show_at_once(spaces[shown]);
                settle(&mut new);
            }
        }
        new.stop_expecting();
        settle(&mut new);
        let rects = |w: &World| -> Vec<Vec<(u64, Rect)>> {
            let space = |s: &WorkspaceState| {
                let mut all: Vec<_> = s.windows.iter().map(|w| (w.id.0, w.rect)).collect();
                all.sort_by_key(|(id, _)| *id);
                all
            };
            w.state().iter().map(space).collect()
        };
        assert_eq!(rects(&new), rects(&old));
    }
}
