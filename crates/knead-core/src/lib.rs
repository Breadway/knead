//! Knead's decisions: where windows go, how they move, and what keys do.
//!
//! Nothing here knows about Wayland or the GPU, so all of it can be tested
//! without a display.

pub mod action;
pub mod config;
pub mod desk;
pub mod geom;
pub mod layout;
pub mod mirror;
mod motion;
pub mod rules;
pub mod spring;
pub mod theme;
pub mod tree;
pub mod world;

pub use action::{Action, Direction, WorkspaceRef};
pub use geom::{Point, Rect};
pub use motion::Motion;
pub use world::{Placed, WindowId, World};
