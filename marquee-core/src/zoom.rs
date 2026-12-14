//! Interface size math: a uniform zoom of the main window.
//!
//! Keep normal desktops at their OS scale, enlarge large displays and allow
//! the compact layout to fit small or heavily scaled desktops.

use crate::window_math::{fit_scale, preferred_size};

/// Stored values for the setting. 0 is Auto.
pub const CHOICES: [u32; 6] = [0, 100, 125, 150, 175, 200];

const DESIGN_SHORT_EDGE: f32 = 1080.0;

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
/// by the OS scale). Enlarge only while the preferred layout fits. Below
/// 100%, shrink only as much as the compact layout requires.
pub fn zoom_for(setting: u32, logical_w: f32, logical_h: f32) -> f32 {
    if !logical_w.is_finite() || !logical_h.is_finite() || logical_w <= 0.0 || logical_h <= 0.0 {
        return 1.0;
    }
    let fit = fit_scale(logical_w, logical_h);
    if fit < 1.0 {
        return fit;
    }
    let wanted = if setting == 0 {
        logical_w.min(logical_h) / DESIGN_SHORT_EDGE
    } else {
        setting as f32 / 100.0
    };
    let (w, h) = preferred_size(logical_h > logical_w);
    let room = (logical_w / w).min(logical_h / h);
    // Keep 1/8 steps for crisp text, rounding the cap down to avoid overshoot.
    ((wanted * 8.0).round().min((room * 8.0).floor()) / 8.0).max(1.0)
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
        assert_eq!(zoom_for(200, 1400.0, 800.0), 1.0);
    }

    #[test]
    fn compact_desktops_keep_os_scaling_until_the_layout_runs_out_of_room() {
        for setting in [0, 100, 200] {
            assert_eq!(zoom_for(setting, 960.0, 540.0), 1.0);
            assert_eq!(zoom_for(setting, 768.0, 432.0), 0.8);
            assert_eq!(zoom_for(setting, 1024.0, 480.0), 480.0 / 540.0);
        }
        assert_eq!(zoom_for(0, 0.0, 0.0), 1.0);
        assert_eq!(zoom_for(0, f32::NAN, 480.0), 1.0);
    }

    #[test]
    fn portrait_auto_uses_the_short_edge() {
        assert_eq!(zoom_for(0, 720.0, 1280.0), 1.0);
        assert_eq!(zoom_for(0, 1080.0, 1920.0), 1.0);
        assert_eq!(zoom_for(0, 2160.0, 3840.0), 2.0);
        assert_eq!(zoom_for(0, 576.0, 1024.0), 0.8);
    }

    #[test]
    fn labels_line_up_with_choices() {
        assert_eq!(labels().len(), CHOICES.len());
        assert_eq!(index_of(0), 0);
        assert_eq!(index_of(150), 3);
        assert_eq!(index_of(999), 0);
    }
}
