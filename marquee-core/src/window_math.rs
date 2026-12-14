//! Window sizing math shared across windowed / borderless fullscreen placement.

pub const PREFERRED_W: f32 = 1280.0;
pub const PREFERRED_H: f32 = 720.0;
pub const MIN_W: f32 = 960.0;
pub const MIN_H: f32 = 540.0;
const MARGIN_PX: i32 = 48;

pub fn preferred_size(portrait: bool) -> (f32, f32) {
    if portrait {
        (PREFERRED_H, PREFERRED_W)
    } else {
        (PREFERRED_W, PREFERRED_H)
    }
}

/// Keep in sync with AppWindow. Portrait still needs room for the header.
pub fn minimum_size(portrait: bool) -> (f32, f32) {
    if portrait {
        (720.0, MIN_W)
    } else {
        (MIN_W, MIN_H)
    }
}

/// Largest scale that leaves room for the compact layout in this viewport.
pub fn fit_scale(width: f32, height: f32) -> f32 {
    let (min_w, min_h) = minimum_size(height > width);
    (width / min_w).min(height / min_h)
}

/// Initial client size in physical pixels. Preserve space for the frame even
/// when the minimum logical layout needs a smaller scale to fit the desktop.
pub fn compute_windowed_size(mon_w: i32, mon_h: i32, scale: f32) -> (i32, i32) {
    let scale = scale.max(0.1);
    let mon_w = mon_w.max(1);
    let mon_h = mon_h.max(1);
    let avail_w = (mon_w - MARGIN_PX * 2).max(1);
    let avail_h = (mon_h - MARGIN_PX * 2).max(1);

    let (w, h) = preferred_size(mon_h > mon_w);
    let pref_w = (w * scale).round() as i32;
    let pref_h = (h * scale).round() as i32;
    (pref_w.min(avail_w), pref_h.min(avail_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windowed_size_clamps_high_dpi_to_monitor() {
        assert_eq!(compute_windowed_size(1920, 1080, 2.0), (1824, 984));
        assert_eq!(compute_windowed_size(1920, 1080, 1.0), (1280, 720));
        assert_eq!(compute_windowed_size(1024, 600, 1.0), (928, 504));
        assert_eq!(compute_windowed_size(0, -1, 2.0), (1, 1));
    }

    #[test]
    fn portrait_keeps_a_usable_header_and_tall_layout() {
        assert_eq!(compute_windowed_size(1080, 1920, 1.0), (720, 1280));
        assert_eq!(compute_windowed_size(720, 1280, 1.5), (624, 1184));
        assert_eq!(fit_scale(720.0, 1280.0), 1.0);
        assert_eq!(fit_scale(540.0, 960.0), 0.75);
    }
}
