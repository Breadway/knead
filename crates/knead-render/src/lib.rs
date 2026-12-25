//! The only crate in Knead that touches a graphics API.
//!
//! The rest of Knead describes what should be on screen with [`Item`]s and
//! never says how to draw it, so OpenGL can be replaced by Vulkan here alone.

mod nested;
mod scene;

pub use nested::Nested;
pub use scene::{Border, Item};
