pub type Rgb = (u8, u8, u8);

const MAX_SAMPLES: usize = 6000;
const BINS: usize = 36;

/// Keep both gradient stops bright enough for the theme's dark button text.
/// A floor on weighted sRGB survives interpolation across gradients and fades.
/// The sRGB decoder is convex, so 150/255 guarantees relative luminance >= 0.30
/// even for the darkest mix, leaving headroom for 8-bit rounding.
pub fn readable_accent(rgb @ (r, g, b): Rgb) -> Rgb {
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    if luma >= 150.0 {
        return rgb;
    }
    // Mix just enough white into the original hue. Round up so normalizing
    // an already corrected cache entry leaves its bytes unchanged.
    let white = (150.0 - luma) / (255.0 - luma);
    let lift = |v: u8| (v as f32 + (255 - v) as f32 * white).ceil() as u8;
    (lift(r), lift(g), lift(b))
}

/// Extracts a primary and secondary saturated accent pair from raw RGBA8 pixels.
pub fn accents(raw_rgba: &[u8], w: u32, h: u32) -> Option<(Rgb, Rgb)> {
    accents_order(raw_rgba, w, h, false)
}

/// Extracts a primary and secondary saturated accent pair from raw BGRA8 pixels.
pub fn accents_bgra(raw_bgra: &[u8], w: u32, h: u32) -> Option<(Rgb, Rgb)> {
    accents_order(raw_bgra, w, h, true)
}

fn accents_order(raw: &[u8], w: u32, h: u32, bgra: bool) -> Option<(Rgb, Rgb)> {
    let px = (w as usize).saturating_mul(h as usize);
    if px == 0 || raw.len() < px * 4 {
        return None;
    }
    let stride = (px / MAX_SAMPLES).max(1);

    let mut weight = [0f32; BINS];
    let mut sum = [(0f32, 0f32, 0f32); BINS];
    let mut total = 0f32;

    let mut i = 0usize;
    while i < px {
        let o = i * 4;
        let (r, g, b, a) = if bgra {
            (raw[o + 2], raw[o + 1], raw[o], raw[o + 3])
        } else {
            (raw[o], raw[o + 1], raw[o + 2], raw[o + 3])
        };
        i += stride;
        if a < 128 {
            continue;
        }
        let (h_deg, s, l) = rgb_to_hsl(r, g, b);
        if s < 0.18 || !(0.12..=0.92).contains(&l) {
            continue;
        }
        let wt = s * s * (1.0 - (l - 0.5).abs());
        let bin = ((h_deg / 360.0 * BINS as f32) as usize).min(BINS - 1);
        weight[bin] += wt;
        let s3 = &mut sum[bin];
        s3.0 += r as f32 * wt;
        s3.1 += g as f32 * wt;
        s3.2 += b as f32 * wt;
        total += wt;
    }

    if total <= 0.0 {
        return None;
    }
    let best = (0..BINS).max_by(|&a, &b| {
        weight[a]
            .partial_cmp(&weight[b])
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    if weight[best] <= 0.0 {
        return None;
    }
    let (sr, sg, sb) = sum[best];
    let inv = 1.0 / weight[best];
    let (hue, _, _) = rgb_to_hsl(
        (sr * inv).round() as u8,
        (sg * inv).round() as u8,
        (sb * inv).round() as u8,
    );

    let a = hsl_to_rgb(hue, 0.72, 0.56);
    let b = hsl_to_rgb((hue + 38.0) % 360.0, 0.66, 0.62);
    Some((readable_accent(a), readable_accent(b)))
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to(r1), to(g1), to(b1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_extracted_stops_are_ready_for_the_cache() {
        for hue in (0..360).step_by(10) {
            let (r, g, b) = hsl_to_rgb(hue as f32, 1.0, 0.5);
            let (a, b) = accents(&[r, g, b, 255], 1, 1).unwrap();
            assert_eq!(a, readable_accent(a));
            assert_eq!(b, readable_accent(b));
        }
        let bright = (0x2e, 0xe6, 0xc8);
        assert_eq!(readable_accent(bright), bright);
    }

    #[test]
    fn solid_red_yields_warm_accent() {
        let raw: Vec<u8> = std::iter::repeat_n([220u8, 30, 30, 255], 100)
            .flatten()
            .collect();
        let (a, _b) = accents(&raw, 10, 10).expect("red should yield an accent");
        assert!(a.0 > a.1 && a.0 > a.2);

        let bgra: Vec<u8> = std::iter::repeat_n([30u8, 30, 220, 255], 100)
            .flatten()
            .collect();
        assert_eq!(accents_bgra(&bgra, 10, 10), Some((a, _b)));
    }

    #[test]
    fn grey_art_has_no_accent() {
        let raw: Vec<u8> = std::iter::repeat_n([128u8, 128, 128, 255], 100)
            .flatten()
            .collect();
        assert!(accents(&raw, 10, 10).is_none());
    }
}
