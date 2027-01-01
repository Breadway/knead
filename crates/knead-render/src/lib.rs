//! The only crate in Knead that touches a graphics API.
//!
//! The rest of Knead describes what should be on screen with [`Item`]s and
//! never says how to draw it, so OpenGL can be replaced by Vulkan here alone.

mod blur;
mod colour;
mod copy;
mod display;
mod gfx;
mod hidden;
mod nested;
mod pointers;
mod scene;
mod screen;
mod shaders;
mod text;
mod timer;
mod tint;
mod vulkan;

pub use blur::Blur;
pub use colour::{ColourSpace, HdrDisplay, HdrOutputMetadata, parse_edid_hdr};
pub use copy::Target;
pub use display::Display;
pub use hidden::{Hidden, Shared};
pub use nested::Nested;
pub mod timing;
pub use scene::{
    Align, Border, Effects, Item, Join, Label, Mirror, Panel, Pointer, Shadow, Wallpaper, Window,
};
pub use screen::{Found, PixelSize, Plan, Screen, Vary, Wanted};
