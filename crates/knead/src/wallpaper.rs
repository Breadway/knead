//! The picture behind the windows. It is read on another thread, cut to the
//! size of the screen, and then lives only in the GPU's memory.

use std::{io::BufReader, path::Path, time::Duration};

use image::{ImageDecoder, ImageReader, RgbaImage, imageops::FilterType};
use knead_core::spring::{Spring, SpringConfig};
use knead_render::{Item, Wallpaper};
use smithay::reexports::calloop::{RegistrationToken, channel, timer::TimeoutAction};
use tracing::warn;

use crate::state::Knead;

/// A picture that would need more than this to read is refused.
const MOST_MEMORY: u64 = 1 << 30;

#[derive(Default)]
pub struct Wall {
    /// What is shown, or being read.
    path: String,
    size: (u32, u32),
    shown: bool,
    fade: Option<Spring>,
    waiting: Option<RegistrationToken>,
}

impl Wall {
    pub fn animating(&self) -> bool {
        self.fade.is_some()
    }

    /// Returns true when the old picture is no longer needed.
    pub fn step(&mut self, spring: SpringConfig, dt: f64) -> bool {
        let Some(fade) = &mut self.fade else {
            return false;
        };
        fade.step(spring, dt);
        let done = fade.settled();
        if done {
            self.fade = None;
        }
        done
    }
}

fn read(path: &Path, (w, h): (u32, u32)) -> image::ImageResult<RgbaImage> {
    let mut reader = ImageReader::new(BufReader::new(std::fs::File::open(path)?));
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MOST_MEMORY);
    reader.limits(limits);
    let mut decoder = reader.with_guessed_format()?.into_decoder()?;
    let turned = decoder.orientation()?;
    let mut picture = image::DynamicImage::from_decoder(decoder)?;
    picture.apply_orientation(turned);
    Ok(picture
        .resize_to_fill(w, h, FilterType::CatmullRom)
        .into_rgba8())
}

impl Knead {
    /// Show the picture the settings name, if it is not up already.
    pub fn use_wallpaper(&mut self) {
        let path = self.world.look.wallpaper.clone();
        let size = self
            .output
            .current_mode()
            .map_or((0, 0), |m| (m.size.w.max(1) as u32, m.size.h.max(1) as u32));
        if (self.wall.path == path && self.wall.size == size) || size == (0, 0) {
            return;
        }
        let same = self.wall.path == path;
        (self.wall.path, self.wall.size) = (path.clone(), size);
        if path.is_empty() {
            self.gfx.clear_wallpaper(&self.output.name());
            self.wall.shown = false;
            self.wall.fade = None;
            return self.queue_redraw();
        }
        let (send, made) = channel::channel();
        let (wanted, main) = (path.clone(), self.output.name());
        let added = self.handle.insert_source(made, move |event, (), state| {
            state.watch.woke(crate::slow::Why::Wallpaper);
            let channel::Event::Msg(made) = event else {
                return;
            };
            state.on(&main, |state| {
                if (&state.wall.path, state.wall.size) == (&wanted, size) {
                    match made {
                        Ok(picture) => state.show_wallpaper(&picture, same),
                        Err(error) => warn!("wallpaper {wanted}: {error}"),
                    }
                }
            });
        });
        if let Err(error) = added {
            return warn!("wallpaper: {error}");
        }
        std::thread::spawn(move || {
            let _ = send.send(read(Path::new(&path), size));
        });
    }

    fn show_wallpaper(&mut self, picture: &RgbaImage, same: bool) {
        let (w, h) = picture.dimensions();
        if let Err(error) =
            self.gfx
                .set_wallpaper(&self.output.name(), picture, (w as i32, h as i32))
        {
            return warn!("wallpaper: {error:#}");
        }
        self.wall.shown = true;
        self.wall.fade = (!same).then(|| {
            let mut fade = Spring::at(0.0, 0.004);
            fade.target = 1.0;
            fade
        });
        if same {
            self.gfx.drop_old_wallpaper(&self.output.name());
        }
        self.queue_redraw();
    }

    /// The screen changed size. Read the picture again once it stops.
    pub fn refit_wallpaper(&mut self) {
        if let Some(token) = self.wall.waiting.take() {
            self.handle.remove(token);
        }
        let main = self.output.name();
        self.wall.waiting = self.timer(Duration::from_millis(400), move |state| {
            state.on(&main, |state| {
                state.wall.waiting = None;
                state.use_wallpaper();
            });
            TimeoutAction::Drop
        });
    }

    pub fn draw_wallpaper(&self, items: &mut Vec<Item>) {
        if self.wall.shown {
            let alpha = self.wall.fade.map_or(1.0, |f| f.value.clamp(0.0, 1.0));
            items.push(Item::Wallpaper(Wallpaper {
                area: smithay::utils::Rectangle::from_size(self.screen_size()),
                alpha: alpha as f32,
            }));
        }
    }
}
