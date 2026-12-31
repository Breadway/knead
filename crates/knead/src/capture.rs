//! Lets screenshot tools read the screen. Refused while it is locked.

use smithay::{
    output::{Output, WeakOutput},
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm},
    utils::Transform,
    wayland::{
        image_capture_source::{
            ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
            OutputCaptureSourceState,
        },
        image_copy_capture::{
            BufferConstraints, CaptureFailureReason, Frame, ImageCopyCaptureHandler,
            ImageCopyCaptureState, Session, SessionRef,
        },
        shm::with_buffer_contents_mut,
    },
};

use crate::state::Knead;

pub struct Capture {
    pub outputs: OutputCaptureSourceState,
    pub copies: ImageCopyCaptureState,
    pub sessions: Vec<Session>,
    /// Filled from the next frame that is drawn.
    pub frames: Vec<(String, Frame)>,
}

fn output_of(source: &ImageCaptureSource) -> Option<Output> {
    source.user_data().get::<WeakOutput>()?.upgrade()
}

/// Put a picture in an app's memory. Says whether it fits.
pub fn fill(buffer: &WlBuffer, picture: &[u8], (w, h): (i32, i32)) -> bool {
    let copied = with_buffer_contents_mut(buffer, |bytes, length, data| {
        let row = (w * 4) as usize;
        let (offset, stride) = (data.offset as usize, data.stride as usize);
        let rows = h as usize;
        let fits = rows > 0
            && data.width >= w
            && data.height >= h
            && stride >= row
            && offset + stride * (rows - 1) + row <= length
            && picture.len() >= row * rows;
        if fits {
            for (y, line) in picture.chunks_exact(row).take(rows).enumerate() {
                // SAFETY: the bounds were checked just above, and the app's
                // memory cannot overlap ours.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        line.as_ptr(),
                        bytes.add(offset + y * stride),
                        row,
                    );
                }
            }
        }
        fits
    });
    copied.unwrap_or(false)
}

impl ImageCaptureSourceHandler for Knead {}

impl OutputCaptureSourceHandler for Knead {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.capture.outputs
    }

    fn output_source_created(&mut self, source: ImageCaptureSource, output: &Output) {
        source.user_data().insert_if_missing(|| output.downgrade());
    }
}

impl ImageCopyCaptureHandler for Knead {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.capture.copies
    }

    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        if self.locked() || self.paused() {
            return None;
        }
        let size = output_of(source)?.current_mode()?.size;
        Some(BufferConstraints {
            size: (size.w, size.h).into(),
            shm: vec![wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888],
            dma: None,
        })
    }

    fn new_session(&mut self, session: Session) {
        self.capture.sessions.push(session);
    }

    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        let output = output_of(&session.source()).filter(|_| !self.locked() && !self.paused());
        let Some(name) = output.map(|o| o.name()) else {
            return frame.fail(CaptureFailureReason::Stopped);
        };
        self.capture.frames.push((name.clone(), frame));
        self.on(&name, Self::queue_redraw);
    }

    fn session_destroyed(&mut self, session: SessionRef) {
        self.capture.sessions.retain(|s| **s != session);
    }
}

impl Knead {
    /// Give the picture just drawn to whoever asked for it. Rows run from the
    /// top, with blue first in each pixel.
    pub fn deliver_captures(&mut self, picture: Option<&[u8]>) {
        let size = self.output.current_mode().map_or((0, 0).into(), |m| m.size);
        let locked = self.locked() || self.paused();
        let here = self.output.name();
        let ours = self.capture.frames.extract_if(.., |(on, _)| *on == here);
        for (_, frame) in ours.collect::<Vec<_>>() {
            let Some(picture) = picture.filter(|_| !locked) else {
                frame.fail(CaptureFailureReason::Unknown);
                continue;
            };
            if fill(&frame.buffer(), picture, (size.w, size.h)) {
                frame.success(Transform::Normal, None, self.uptime());
            } else {
                frame.fail(CaptureFailureReason::BufferConstraints);
            }
        }
    }
}
