//! The only crate in Knead that touches a graphics API.
//!
//! The rest of Knead describes what should be on screen with [`Item`]s and
//! never says how to draw it, so OpenGL can be replaced by Vulkan here alone.

mod blur;
mod copy;
mod display;
mod nested;
mod pointers;
mod scene;
mod screen;
mod shaders;
mod text;
mod timer;

pub use blur::Blur;
pub use copy::Target;
pub use display::Display;
pub use nested::Nested;
pub use scene::{
    Align, Border, Effects, Item, Join, Label, Panel, Pointer, Shadow, Wallpaper, Window,
};
pub use screen::{Found, PixelSize, Plan, Screen, Wanted};

/// What is behind everything.
const CLEAR: [f32; 4] = [0.043, 0.063, 0.075, 1.0];
