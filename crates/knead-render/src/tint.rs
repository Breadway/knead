//! Changes the colours of a whole screen, for night light. The graphics chip
//! does it if it can, on the way to the screen, which costs nothing.

use anyhow::{Context, Result};
use smithay::{
    backend::renderer::{
        element::{Element, Id, RenderElement},
        utils::CommitCounter,
    },
    reexports::drm::control::{Device, crtc},
    utils::{Buffer, Physical, Rectangle, Scale, Size, user_data::UserDataMap},
};

use crate::gfx::Gfx;

/// How much of each colour goes into each, row by row.
pub type Matrix = [f64; 9];

pub const PLAIN: Matrix = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// The kernel's numbers: a sign, 31 bits, and 32 bits of fraction.
fn fixed(n: f64) -> u64 {
    let size = (n.abs() * f64::from(2.0f32.powi(32))).round() as u64;
    if n < 0.0 { size | 1 << 63 } else { size }
}

/// Have the graphics chip do it, or stop. Fails if it does not know how.
pub fn set(card: &impl Device, crtc: crtc::Handle, matrix: Option<&Matrix>) -> Result<()> {
    let all = card.get_properties(crtc)?;
    let found = all.iter().find(|(property, _)| {
        let about = card.get_property(**property);
        about.is_ok_and(|a| a.name().to_bytes() == b"CTM")
    });
    let (property, now) = found.context("the graphics chip cannot")?;
    let Some(matrix) = matrix else {
        if *now != 0 {
            card.set_property(crtc, *property, 0)?;
        }
        return Ok(());
    };
    let blob: u64 = card.create_property_blob(&matrix.map(fixed))?.into();
    let set = card.set_property(crtc, *property, blob);
    // The screen keeps its own hold on it.
    let _ = card.destroy_property_blob(blob);
    Ok(set?)
}

/// The same, drawn over everything. It can only make colours weaker, and not
/// mix them, which is all that night light does.
#[derive(Debug, Clone)]
pub struct Tint {
    id: Id,
    commit: CommitCounter,
    keep: [f32; 3],
    size: Size<i32, Physical>,
}

impl Tint {
    pub fn new(old: Option<Self>, matrix: &Matrix) -> Self {
        let keep = [matrix[0], matrix[4], matrix[8]].map(|n| n as f32);
        let mut tint = old.unwrap_or_else(|| Self {
            id: Id::new(),
            commit: CommitCounter::default(),
            keep,
            size: Size::default(),
        });
        if tint.keep != keep {
            tint.keep = keep;
            tint.commit.increment();
        }
        tint
    }

    pub fn over(&self, size: Size<i32, Physical>) -> Self {
        Self {
            size,
            ..self.clone()
        }
    }
}

impl Element for Tint {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((f64::from(self.size.w), f64::from(self.size.h)).into())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size)
    }
}

impl<R: Gfx> RenderElement<R> for Tint {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        _: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        R::tint(frame, dst, damage, self.keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_the_kernels() {
        assert_eq!(fixed(1.0), 1 << 32);
        assert_eq!(fixed(0.5), 1 << 31);
        assert_eq!(fixed(-1.0), 1 << 63 | 1 << 32);
    }

    #[test]
    fn a_new_tint_is_drawn_again() {
        let warm = [1.0, 0.0, 0.0, 0.0, 0.8, 0.0, 0.0, 0.0, 0.5];
        let first = Tint::new(None, &warm);
        let same = Tint::new(Some(first.clone()), &warm);
        assert_eq!(first.commit, same.commit);
        let plain = Tint::new(Some(first.clone()), &PLAIN);
        assert_ne!(first.commit, plain.commit);
    }
}
