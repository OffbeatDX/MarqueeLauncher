//! Interface size math: a uniform zoom of the main window.
//!
//! The layout is designed for a 1280x720 to 1920x1080 logical screen. On a
//! larger display at 100% OS scaling (1440p, or a 4K TV), scaling the window's
//! rem base size enlarges every rem-based control uniformly without clipping the
//! minimum 1280x720 layout.

/// Stored values for the setting. 0 is Auto.
pub const CHOICES: [u32; 6] = [0, 100, 125, 150, 175, 200];

/// Logical height the layout is designed to fill at 100%.
const DESIGN_HEIGHT: f32 = 1080.0;
/// Minimum logical layout bounds; Auto / explicit zoom caps never shrink below this.
const MIN_W: f32 = 1280.0;
const MIN_H: f32 = 720.0;

pub fn labels() -> Vec<String> {
    CHOICES
        .iter()
        .map(|&z| {
            if z == 0 {
                "Auto (fit screen)".to_string()
            } else {
                format!("{z}%")
            }
        })
        .collect()
}

pub fn index_of(zoom: u32) -> i32 {
    CHOICES.iter().position(|&z| z == zoom).unwrap_or(0) as i32
}

/// The zoom factor for a monitor of `logical_w` x `logical_h` (already divided
/// by the OS scale): Auto fills the screen as the design does at 1080p, never
/// shrinking below 100%. Explicit sizes are capped to what still leaves room
/// for the minimum layout.
pub fn zoom_for(setting: u32, logical_w: f32, logical_h: f32) -> f32 {
    if logical_w <= 0.0 || logical_h <= 0.0 {
        return 1.0;
    }
    let wanted = if setting == 0 {
        (logical_h / DESIGN_HEIGHT).max(1.0)
    } else {
        setting as f32 / 100.0
    };
    let room = (logical_w / MIN_W).min(logical_h / MIN_H).max(1.0);
    // Round to 1/8 steps so text lands on crisp sizes.
    ((wanted.min(room) * 8.0).round() / 8.0).max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_fills_the_screen_like_1080p_does() {
        assert_eq!(zoom_for(0, 1920.0, 1080.0), 1.0);
        assert_eq!(zoom_for(0, 2560.0, 1440.0), 1.375);
        assert_eq!(zoom_for(0, 3840.0, 2160.0), 2.0);
        assert_eq!(zoom_for(0, 1366.0, 768.0), 1.0);
    }

    #[test]
    fn explicit_sizes_are_capped_to_what_fits() {
        assert_eq!(zoom_for(150, 3840.0, 2160.0), 1.5);
        assert_eq!(zoom_for(200, 1920.0, 1080.0), 1.5);
        assert_eq!(zoom_for(100, 2560.0, 1440.0), 1.0);
    }

    #[test]
    fn labels_line_up_with_choices() {
        assert_eq!(labels().len(), CHOICES.len());
        assert_eq!(index_of(0), 0);
        assert_eq!(index_of(150), 3);
        assert_eq!(index_of(999), 0);
    }
}
