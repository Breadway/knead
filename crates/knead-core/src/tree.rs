//! The split tree behind one workspace.

use serde::{Deserialize, Serialize};

use crate::{geom::Rect, world::WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Side by side.
    Row,
    /// One above the other.
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(WindowId),
    Split {
        axis: Axis,
        ratio: f64,
        a: Box<Node>,
        b: Box<Node>,
    },
}

pub(crate) const MIN_RATIO: f64 = 0.1;

impl Node {
    pub fn contains(&self, id: WindowId) -> bool {
        match self {
            Node::Leaf(leaf) => *leaf == id,
            Node::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    /// Put `id` beside the window `at`. Returns false if `at` is not here.
    pub fn insert(&mut self, id: WindowId, at: WindowId, side: Side) -> bool {
        match self {
            Node::Leaf(leaf) if *leaf == at => {
                let (old, new) = (Box::new(Node::Leaf(at)), Box::new(Node::Leaf(id)));
                let first = matches!(side, Side::Left | Side::Top);
                let (a, b) = if first { (new, old) } else { (old, new) };
                let axis = match side {
                    Side::Left | Side::Right => Axis::Row,
                    Side::Top | Side::Bottom => Axis::Column,
                };
                *self = Node::Split {
                    axis,
                    ratio: 0.5,
                    a,
                    b,
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => a.insert(id, at, side) || b.insert(id, at, side),
        }
    }

    /// The tree without `id`; its neighbour takes the space.
    pub fn without(self, id: WindowId) -> Option<Node> {
        match self {
            Node::Leaf(leaf) => (leaf != id).then_some(Node::Leaf(leaf)),
            Node::Split { axis, ratio, a, b } => match (a.without(id), b.without(id)) {
                (Some(a), Some(b)) => Some(Node::Split {
                    axis,
                    ratio,
                    a: Box::new(a),
                    b: Box::new(b),
                }),
                (one, other) => one.or(other),
            },
        }
    }

    pub fn swap(&mut self, x: WindowId, y: WindowId) {
        match self {
            Node::Leaf(leaf) if *leaf == x => *leaf = y,
            Node::Leaf(leaf) if *leaf == y => *leaf = x,
            Node::Leaf(_) => {}
            Node::Split { a, b, .. } => {
                a.swap(x, y);
                b.swap(x, y);
            }
        }
    }

    /// Flip the split directly around `id`.
    pub fn toggle_axis(&mut self, id: WindowId) -> bool {
        let Node::Split { axis, a, b, .. } = self else {
            return false;
        };
        if **a == Node::Leaf(id) || **b == Node::Leaf(id) {
            *axis = match axis {
                Axis::Row => Axis::Column,
                Axis::Column => Axis::Row,
            };
            return true;
        }
        a.toggle_axis(id) || b.toggle_axis(id)
    }

    /// Move the nearest dividers around `id`. `left` is what still has to be
    /// applied, and each axis is used up by the innermost split that has it.
    pub fn resize(&mut self, id: WindowId, area: Rect, gap: f64, left: &mut (f64, f64)) -> bool {
        let Node::Split { axis, ratio, a, b } = self else {
            return *self == Node::Leaf(id);
        };
        let (first, second) = split(*axis, *ratio, area, gap);
        if !(a.resize(id, first, gap, left) || b.resize(id, second, gap, left)) {
            return false;
        }
        let (delta, length) = match axis {
            Axis::Row => (&mut left.0, area.w - gap),
            Axis::Column => (&mut left.1, area.h - gap),
        };
        if *delta != 0.0 && length > 0.0 {
            *ratio = (*ratio + *delta / length).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
            *delta = 0.0;
        }
        true
    }

    pub fn place(&self, area: Rect, gap: f64, out: &mut Vec<(WindowId, Rect)>) {
        match self {
            Node::Leaf(id) => out.push((*id, area)),
            Node::Split { axis, ratio, a, b } => {
                let (first, second) = split(*axis, *ratio, area, gap);
                a.place(first, gap, out);
                b.place(second, gap, out);
            }
        }
    }
}

fn split(axis: Axis, ratio: f64, r: Rect, gap: f64) -> (Rect, Rect) {
    match axis {
        Axis::Row => {
            let w = ((r.w - gap) * ratio).max(1.0);
            (
                Rect { w, ..r },
                Rect::new(r.x + w + gap, r.y, (r.w - w - gap).max(1.0), r.h),
            )
        }
        Axis::Column => {
            let h = ((r.h - gap) * ratio).max(1.0);
            (
                Rect { h, ..r },
                Rect::new(r.x, r.y + h + gap, r.w, (r.h - h - gap).max(1.0)),
            )
        }
    }
}
