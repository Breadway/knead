//! A workspace's arrangement, with numbered slots in place of windows, so it
//! can be saved and brought back.

use serde::{Deserialize, Serialize};

use crate::{
    geom::Rect,
    tree::{Axis, MIN_RATIO, Node},
    world::{Stack, WindowId},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Shape {
    Split {
        axis: Axis,
        ratio: f64,
        a: Box<Shape>,
        b: Box<Shape>,
    },
    /// One window, or several stacked in one tile.
    Tile { slots: Vec<usize>, front: usize },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    #[serde(default)]
    pub tiles: Option<Shape>,
    /// Slot and place, back to front.
    #[serde(default)]
    pub floating: Vec<(usize, Rect)>,
}

impl Shape {
    pub(crate) fn of(node: &Node, tile: &impl Fn(WindowId) -> Shape) -> Self {
        match node {
            Node::Leaf(id) => tile(*id),
            Node::Split { axis, ratio, a, b } => Self::Split {
                axis: *axis,
                ratio: *ratio,
                a: Box::new(Self::of(a, tile)),
                b: Box::new(Self::of(b, tile)),
            },
        }
    }

    /// Slots are emptied as they are used, so none can be placed twice.
    pub(crate) fn build(
        &self,
        slots: &mut [Option<WindowId>],
        stacks: &mut Vec<Stack>,
    ) -> Option<Node> {
        match self {
            Self::Tile {
                slots: which,
                front,
            } => {
                let front = slots.get(*front).copied().flatten();
                let members: Vec<_> = which
                    .iter()
                    .filter_map(|i| slots.get_mut(*i)?.take())
                    .collect();
                let active = front
                    .filter(|f| members.contains(f))
                    .or(members.first().copied())?;
                if members.len() > 1 {
                    stacks.push(Stack { members, active });
                }
                Some(Node::Leaf(active))
            }
            Self::Split { axis, ratio, a, b } => {
                match (a.build(slots, stacks), b.build(slots, stacks)) {
                    (Some(a), Some(b)) => Some(Node::Split {
                        axis: *axis,
                        ratio: ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO),
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (one, other) => one.or(other),
                }
            }
        }
    }
}
