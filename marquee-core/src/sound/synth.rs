//! The interface sounds, synthesised: no audio files, so no assets of unclear
//! licence. Each cue is a [`Recipe`] of a few decaying tones and an optional
//! filtered-noise burst, rendered once (on the sound thread, when it first
//! starts) into mono f32 PCM at [`RATE`].
//!
//! Tuning: every number that shapes a sound is in the `RECIPES` table below.
//! `peak` sets the loudness (the rendered sound is normalised to it, so it is
//! exact); the user's volume level then scales it (see `mod.rs`, `LEVELS`).
//! Envelopes are a raised-cosine attack then an exponential decay (amplitude
//! falls to 1/e every `decay_ms`), and every sound ends with a short
//! raised-cosine fade so it starts and stops at zero: no clicks.
//!
//! None of these have been checked by ear yet. The intent, per cue:
//! - `Tick`/`TickAlt`: a tiny, soft wooden tick, under 25 ms so a held
//!   direction (~20 a second) never overlaps itself; the two alternate with a
//!   slightly different pitch, so a held direction ratchets rather than buzzes.
//! - `Launch`: a rising fifth, two clean notes; the one confident sound.
//! - `Open`: a light upward glide. `Close`: a lower, softer downward glide.
//! - `Error`: two soft, low, falling notes; warm (a few harmonics), not a buzz.
//! - `Chime`: a two-note bell (a slightly inharmonic partial) with a long tail.

use super::Cue;

/// Sample rate of every rendered cue. The output stream asks Windows to
/// convert it to the device's own rate (`AUTOCONVERTPCM`).
pub(crate) const RATE: u32 = 48_000;

/// Every sound ends with a raised-cosine fade this long.
const END_FADE_MS: f32 = 6.0;

/// One decaying tone: a fundamental plus partials, with an optional glide.
pub(crate) struct Tone {
    /// When it starts, from the start of the sound.
    pub at_ms: f32,
    pub hz: f32,
    /// The pitch it glides to (linearly, over `glide_ms`); `hz` for none.
    pub glide_hz: f32,
    pub glide_ms: f32,
    /// Level relative to the other parts of the sound (before normalising).
    pub amp: f32,
    pub attack_ms: f32,
    pub decay_ms: f32,
    /// (frequency multiple, relative amplitude), the fundamental included.
    pub partials: &'static [(f32, f32)],
}

/// A burst of white noise through a one-pole high-pass and low-pass: the
/// "tick" texture. Deterministic (fixed seed), so the bank is the same every run.
pub(crate) struct Noise {
    pub amp: f32,
    pub attack_ms: f32,
    pub decay_ms: f32,
    pub hp_hz: f32,
    pub lp_hz: f32,
}

pub(crate) struct Recipe {
    pub len_ms: f32,
    /// Peak level, linear full scale, at the loudest volume level.
    pub peak: f32,
    pub tones: &'static [Tone],
    pub noise: Option<Noise>,
}

const PURE: &[(f32, f32)] = &[(1.0, 1.0), (2.0, 0.10)];
const TICK_PARTIALS: &[(f32, f32)] = &[(1.0, 1.0), (2.01, 0.25)];
const BRIGHT: &[(f32, f32)] = &[(1.0, 1.0), (2.0, 0.18), (3.0, 0.06)];
const WARM: &[(f32, f32)] = &[(1.0, 1.0), (2.0, 0.30), (3.0, 0.12)];
/// 2.76× is the second mode of a struck bar: what makes it a bell.
const BELL: &[(f32, f32)] = &[(1.0, 1.0), (2.0, 0.20), (2.76, 0.12), (5.4, 0.04)];

const fn tone(at_ms: f32, hz: f32, amp: f32, attack_ms: f32, decay_ms: f32) -> Tone {
    Tone {
        at_ms,
        hz,
        glide_hz: hz,
        glide_ms: 1.0,
        amp,
        attack_ms,
        decay_ms,
        partials: PURE,
    }
}

const TICK_NOISE: Noise = Noise {
    amp: 0.5,
    attack_ms: 0.3,
    decay_ms: 1.5,
    hp_hz: 2_000.0,
    lp_hz: 7_000.0,
};

/// The tick's tone: a short downward chirp with a faint second partial.
const fn tick_tone(hz: f32, to_hz: f32) -> Tone {
    Tone {
        glide_hz: to_hz,
        glide_ms: 15.0,
        partials: TICK_PARTIALS,
        ..tone(0.0, hz, 1.0, 0.5, 3.0)
    }
}

const TICK: Recipe = Recipe {
    len_ms: 20.0,
    peak: 0.12,
    tones: &[tick_tone(1_700.0, 1_500.0)],
    noise: Some(TICK_NOISE),
};

/// About 4% lower: alternated with `TICK`.
const TICK_ALT: Recipe = Recipe {
    tones: &[tick_tone(1_630.0, 1_440.0)],
    ..TICK
};

/// Long enough for the second note to ring out (it is down to about 1.5% by
/// the end) rather than being faded off mid-decay, which sounded cut short.
const LAUNCH: Recipe = Recipe {
    len_ms: 700.0,
    peak: 0.26,
    tones: &[
        // A5, then E6 a fifth above.
        Tone {
            partials: BRIGHT,
            ..tone(0.0, 880.0, 0.8, 2.0, 70.0)
        },
        Tone {
            partials: BRIGHT,
            ..tone(75.0, 1_318.5, 1.0, 2.0, 150.0)
        },
    ],
    noise: None,
};

const OPEN: Recipe = Recipe {
    len_ms: 130.0,
    peak: 0.16,
    tones: &[Tone {
        glide_hz: 1_320.0,
        glide_ms: 40.0,
        ..tone(0.0, 880.0, 1.0, 2.0, 28.0)
    }],
    noise: None,
};

const CLOSE: Recipe = Recipe {
    len_ms: 140.0,
    peak: 0.12,
    tones: &[Tone {
        glide_hz: 440.0,
        glide_ms: 60.0,
        ..tone(0.0, 660.0, 1.0, 3.0, 32.0)
    }],
    noise: None,
};

const ERROR: Recipe = Recipe {
    len_ms: 260.0,
    peak: 0.18,
    tones: &[
        // G4 then E♭4: a soft falling "uh-oh", not a buzzer.
        Tone {
            partials: WARM,
            ..tone(0.0, 392.0, 1.0, 4.0, 55.0)
        },
        Tone {
            partials: WARM,
            ..tone(90.0, 311.1, 1.0, 4.0, 55.0)
        },
    ],
    noise: None,
};

const CHIME: Recipe = Recipe {
    len_ms: 1_100.0,
    peak: 0.20,
    tones: &[
        // C6 then G6.
        Tone {
            partials: BELL,
            ..tone(0.0, 1_046.5, 0.8, 2.0, 300.0)
        },
        Tone {
            partials: BELL,
            ..tone(120.0, 1_568.0, 1.0, 2.0, 300.0)
        },
    ],
    noise: None,
};

pub(crate) fn recipe(cue: Cue) -> &'static Recipe {
    match cue {
        Cue::Tick => &TICK,
        Cue::TickAlt => &TICK_ALT,
        Cue::Launch => &LAUNCH,
        Cue::Open => &OPEN,
        Cue::Close => &CLOSE,
        Cue::Error => &ERROR,
        Cue::Chime => &CHIME,
    }
}

fn samples(ms: f32) -> usize {
    (ms * RATE as f32 / 1000.0).round() as usize
}

/// Raised-cosine attack, then exponential decay. `t` from the part's start.
fn envelope(t_ms: f32, attack_ms: f32, decay_ms: f32) -> f32 {
    if t_ms < 0.0 {
        0.0
    } else if t_ms < attack_ms {
        0.5 - 0.5 * (std::f32::consts::PI * t_ms / attack_ms).cos()
    } else {
        (-(t_ms - attack_ms) / decay_ms).exp()
    }
}

/// A one-pole low-pass coefficient for `hz`.
fn one_pole(hz: f32) -> f32 {
    1.0 - (-std::f32::consts::TAU * hz / RATE as f32).exp()
}

pub(crate) fn render(r: &Recipe) -> Vec<f32> {
    let n = samples(r.len_ms);
    let mut out = vec![0f32; n];
    let ms_per = 1000.0 / RATE as f32;

    for t in r.tones {
        let start = samples(t.at_ms);
        // f64: the phase runs to tens of thousands of radians in the chime.
        let mut phase = 0f64;
        for (k, s) in out.iter_mut().enumerate().skip(start) {
            let local = (k - start) as f32 * ms_per;
            let g = (local / t.glide_ms).min(1.0);
            let hz = t.hz + (t.glide_hz - t.hz) * g;
            let env = envelope(local, t.attack_ms, t.decay_ms);
            let v: f32 = t
                .partials
                .iter()
                .map(|&(m, a)| a * (phase * m as f64).sin() as f32)
                .sum();
            *s += t.amp * env * v;
            phase += std::f64::consts::TAU * hz as f64 / RATE as f64;
        }
    }

    if let Some(nz) = &r.noise {
        let mut seed: u32 = 0x9E37_79B9;
        let (a_hp, a_lp) = (one_pole(nz.hp_hz), one_pole(nz.lp_hz));
        let (mut hp_state, mut lp_state) = (0f32, 0f32);
        for (k, s) in out.iter_mut().enumerate() {
            // xorshift32: white noise in [-1, 1].
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let white = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
            hp_state += a_hp * (white - hp_state);
            let high = white - hp_state;
            lp_state += a_lp * (high - lp_state);
            let env = envelope(k as f32 * ms_per, nz.attack_ms, nz.decay_ms);
            *s += nz.amp * env * lp_state;
        }
    }

    // End fade: the last sample lands on exactly zero.
    let fade = samples(END_FADE_MS).min(n);
    for i in 0..fade {
        let x = (i + 1) as f32 / fade as f32;
        out[n - fade + i] *= 0.5 + 0.5 * (std::f32::consts::PI * x).cos();
    }

    let max = out.iter().fold(0f32, |m, s| m.max(s.abs()));
    if max > 0.0 {
        let k = r.peak / max;
        out.iter_mut().for_each(|s| *s *= k);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peak(v: &[f32]) -> f32 {
        v.iter().fold(0f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn every_cue_has_its_length_and_peak() {
        for cue in Cue::ALL {
            let r = recipe(cue);
            let pcm = render(r);
            assert_eq!(pcm.len(), samples(r.len_ms), "{cue:?}");
            assert!((peak(&pcm) - r.peak).abs() < 1e-4, "{cue:?}");
            // Quiet by design: nothing near full scale even at the top level.
            assert!(r.peak <= 0.3, "{cue:?}");
        }
    }

    #[test]
    fn every_cue_starts_and_ends_at_zero() {
        for cue in Cue::ALL {
            let r = recipe(cue);
            let pcm = render(r);
            assert!(pcm[0].abs() < 1e-4, "{cue:?} starts at {}", pcm[0]);
            let last = *pcm.last().unwrap();
            assert!(last.abs() < 1e-4, "{cue:?} ends at {last}");
            // The attack ramps in: the first 0.1 ms stays well under the peak.
            let head = peak(&pcm[..samples(0.1)]);
            assert!(head < 0.25 * r.peak, "{cue:?} head {head}");
            // And the end fade ramps out.
            let tail = peak(&pcm[pcm.len() - samples(1.0)..]);
            assert!(tail < 0.1 * r.peak, "{cue:?} tail {tail}");
        }
    }

    #[test]
    fn ticks_are_short_enough_never_to_overlap_a_held_direction() {
        // A held direction repeats at about 20 a second (50 ms).
        for cue in [Cue::Tick, Cue::TickAlt] {
            assert!(recipe(cue).len_ms <= 25.0);
        }
        // The two tick variants differ, or alternating them is pointless.
        assert_ne!(render(recipe(Cue::Tick)), render(recipe(Cue::TickAlt)));
    }

    #[test]
    fn close_is_softer_than_open_and_launch_is_the_loudest_ui_cue() {
        assert!(recipe(Cue::Close).peak < recipe(Cue::Open).peak);
        for cue in [Cue::Tick, Cue::Open, Cue::Close, Cue::Error] {
            assert!(recipe(cue).peak < recipe(Cue::Launch).peak, "{cue:?}");
        }
    }

    #[test]
    fn rendering_is_deterministic() {
        assert_eq!(render(recipe(Cue::Tick)), render(recipe(Cue::Tick)));
    }
}
