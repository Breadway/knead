//! Which size screens use when they all show the same picture.

use crate::geom::Rect;

/// Width and height, in the screen's own pixels.
pub type Size = (u16, u16);

/// The largest size that every screen can use.
pub fn shared_size(screens: &[Vec<Size>]) -> Option<Size> {
    let (first, rest) = screens.split_first()?;
    let everywhere = |size: &&Size| rest.iter().all(|sizes| sizes.contains(size));
    let area = |size: &&Size| (u32::from(size.0) * u32::from(size.1), size.0);
    first.iter().filter(everywhere).max_by_key(area).copied()
}

/// The size to draw at when no size is shared: it fits on every screen
/// without being stretched or shrunk.
pub fn common_area(native: &[Size]) -> Option<Size> {
    let width = native.iter().map(|s| s.0).min()?;
    let height = native.iter().map(|s| s.1).min()?;
    Some((width, height))
}

/// Where the picture goes on a screen: in the middle, at its own size.
pub fn centred(picture: Size, screen: Size) -> Rect {
    let start = |screen: u16, picture: u16| f64::from(screen.saturating_sub(picture) / 2);
    Rect::new(
        start(screen.0, picture.0),
        start(screen.1, picture.1),
        f64::from(picture.0),
        f64::from(picture.1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the user's laptop panel lists.
    const LAPTOP: [Size; 7] = [
        (1920, 1200),
        (1920, 1080),
        (1600, 1200),
        (1680, 1050),
        (1280, 1024),
        (1280, 720),
        (1024, 768),
    ];

    #[test]
    fn a_1200p_laptop_and_a_1080p_monitor_both_use_1080p() {
        let monitor = vec![(1920, 1080), (1280, 720), (1024, 768)];
        let both = [LAPTOP.to_vec(), monitor.clone()];
        assert_eq!(shared_size(&both), Some((1920, 1080)));
        assert_eq!(shared_size(&[monitor, LAPTOP.to_vec()]), Some((1920, 1080)));
    }

    #[test]
    fn every_screen_has_to_support_it() {
        let large = vec![(3840, 2160), (1920, 1080), (1280, 720)];
        let small = vec![(1366, 768), (1280, 720)];
        let all = [LAPTOP.to_vec(), large, small];
        assert_eq!(shared_size(&all), Some((1280, 720)));
    }

    #[test]
    fn without_a_shared_size_the_picture_keeps_its_shape() {
        let (tall, wide) = ((1920, 1200), (2560, 1080));
        assert_eq!(shared_size(&[vec![tall], vec![wide]]), None);
        let picture = common_area(&[tall, wide]).unwrap();
        assert_eq!(picture, (1920, 1080));
        assert_eq!(centred(picture, tall), Rect::new(0.0, 60.0, 1920.0, 1080.0));
        assert_eq!(
            centred(picture, wide),
            Rect::new(320.0, 0.0, 1920.0, 1080.0)
        );
    }

    #[test]
    fn no_screens_is_not_a_size() {
        assert_eq!(shared_size(&[]), None);
        assert_eq!(common_area(&[]), None);
    }
}
