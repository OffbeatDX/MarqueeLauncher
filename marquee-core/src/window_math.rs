//! Window sizing math shared across windowed / borderless fullscreen placement.

pub const PREFERRED_W: f32 = 1280.0;
pub const PREFERRED_H: f32 = 720.0;
pub const MIN_W: f32 = PREFERRED_W;
pub const MIN_H: f32 = PREFERRED_H;
const MARGIN_PX: i32 = 48;

/// Compute the initial windowed size in physical pixels centered on a monitor
/// of `mon_w` x `mon_h` at `scale`, clamping to both fit the monitor and stay
/// above the minimum layout dimensions.
pub fn compute_windowed_size(mon_w: i32, mon_h: i32, scale: f32) -> (i32, i32) {
    let scale = scale.max(0.1);
    let mon_w = mon_w.max(1);
    let mon_h = mon_h.max(1);
    let avail_w = (mon_w - MARGIN_PX * 2).max(1);
    let avail_h = (mon_h - MARGIN_PX * 2).max(1);

    let min_w = (MIN_W * scale).round() as i32;
    let min_h = (MIN_H * scale).round() as i32;
    let pref_w = (PREFERRED_W * scale).round() as i32;
    let pref_h = (PREFERRED_H * scale).round() as i32;

    let phys_w = pref_w.min(avail_w).max(min_w).min(mon_w);
    let phys_h = pref_h.min(avail_h).max(min_h).min(mon_h);
    (phys_w, phys_h)
}

#[cfg(test)]
mod tests {
    use super::compute_windowed_size;

    #[test]
    fn windowed_size_clamps_high_dpi_to_monitor() {
        assert_eq!(compute_windowed_size(1920, 1080, 2.0), (1920, 1080));
        assert_eq!(compute_windowed_size(1920, 1080, 1.0), (1280, 720));
    }
}
