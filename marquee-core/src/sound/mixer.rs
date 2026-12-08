//! Mixes the cues that are playing into the output buffer. Lives on the sound
//! thread; pure, so the voice limits and the mixing are unit-tested.

use super::Cue;
use std::sync::Arc;

/// Voices playing at once, all cues together. Past it the oldest fades out.
const MAX_VOICES: usize = 8;

/// A voice cut short (stolen, or the stream closing) fades over this many
/// samples (2 ms at 48 kHz) rather than stopping dead, which would click.
pub(crate) const CUT_FADE: usize = 96;

struct Voice {
    cue: Cue,
    pcm: Arc<[f32]>,
    pos: usize,
    gain: f32,
    /// Samples left of a fade-out, and its length.
    fade: Option<(usize, usize)>,
}

impl Voice {
    fn done(&self) -> bool {
        self.pos >= self.pcm.len() || self.fade.is_some_and(|(left, _)| left == 0)
    }

    /// A voice already fading keeps its fade (they are all a couple of ms).
    fn fade_out(&mut self, len: usize) {
        let len = len.max(1);
        self.fade.get_or_insert((len, len));
    }
}

#[derive(Default)]
pub(crate) struct Mixer {
    voices: Vec<Voice>,
}

impl Mixer {
    /// Start `cue`. A cue past its own voice limit (see `Cue::max_voices`)
    /// fades out its oldest voice first: a held direction keeps at most two
    /// ticks sounding however fast it repeats.
    pub(crate) fn play(&mut self, cue: Cue, pcm: Arc<[f32]>, gain: f32) {
        let same = |v: &Voice| v.cue.family() == cue.family() && v.fade.is_none();
        let mut sounding = self.voices.iter().filter(|v| same(v)).count();
        for v in self.voices.iter_mut() {
            if sounding < cue.max_voices() {
                break;
            }
            if same(v) {
                v.fade_out(CUT_FADE);
                sounding -= 1;
            }
        }
        if self.voices.len() >= MAX_VOICES {
            // Drop a voice that is already fading, or else fade the oldest.
            if let Some(i) = self.voices.iter().position(|v| v.fade.is_some()) {
                self.voices.remove(i);
            } else {
                self.voices[0].fade_out(CUT_FADE);
                if self.voices.len() >= MAX_VOICES * 2 {
                    self.voices.remove(0);
                }
            }
        }
        self.voices.push(Voice {
            cue,
            pcm,
            pos: 0,
            gain,
            fade: None,
        });
    }

    /// Fade out everything that is playing over `len` samples.
    pub(crate) fn fade_all(&mut self, len: usize) {
        self.voices.iter_mut().for_each(|v| v.fade_out(len));
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.voices.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.voices.clear();
    }

    /// Mix into `out`, interleaved with `channels` channels (the same signal
    /// on each). Overwrites `out`; silence when nothing is playing.
    pub(crate) fn render(&mut self, out: &mut [f32], channels: usize) {
        out.fill(0.0);
        let channels = channels.max(1);
        let frames = out.len() / channels;
        for v in self.voices.iter_mut() {
            for frame in 0..frames {
                if v.done() {
                    break;
                }
                let mut s = v.pcm[v.pos] * v.gain;
                if let Some((left, len)) = v.fade.as_mut() {
                    s *= *left as f32 / *len as f32;
                    *left -= 1;
                }
                v.pos += 1;
                for c in 0..channels {
                    out[frame * channels + c] += s;
                }
            }
        }
        self.voices.retain(|v| !v.done());
        out.iter_mut().for_each(|s| *s = limit(*s));
    }
}

/// Transparent below 0.9; above, eases into a ceiling of 1.0 so a pile-up of
/// voices can never clip the output.
fn limit(x: f32) -> f32 {
    const KNEE: f32 = 0.9;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        x.signum() * (KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(v: &[f32]) -> Arc<[f32]> {
        Arc::from(v)
    }

    fn mono(m: &mut Mixer, n: usize) -> Vec<f32> {
        let mut out = vec![0f32; n];
        m.render(&mut out, 1);
        out
    }

    #[test]
    fn overlapping_sounds_add_up() {
        let mut m = Mixer::default();
        m.play(Cue::Open, pcm(&[0.1, 0.1, 0.1]), 1.0);
        m.play(Cue::Error, pcm(&[0.2, 0.2]), 0.5);
        let out = mono(&mut m, 4);
        let want = [0.2, 0.2, 0.1, 0.0];
        for (o, w) in out.iter().zip(want) {
            assert!((o - w).abs() < 1e-6, "{out:?}");
        }
        assert!(m.is_idle(), "finished voices are dropped");
    }

    #[test]
    fn stereo_gets_the_same_signal_on_both_channels() {
        let mut m = Mixer::default();
        m.play(Cue::Open, pcm(&[0.25, 0.5]), 1.0);
        let mut out = vec![9f32; 6];
        m.render(&mut out, 2);
        assert_eq!(out, vec![0.25, 0.25, 0.5, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn a_voice_continues_across_buffers() {
        let mut m = Mixer::default();
        m.play(Cue::Open, pcm(&[0.1, 0.2, 0.3]), 1.0);
        assert_eq!(mono(&mut m, 2), vec![0.1, 0.2]);
        assert!(!m.is_idle());
        assert_eq!(mono(&mut m, 2), vec![0.3, 0.0]);
        assert!(m.is_idle());
    }

    #[test]
    fn held_ticks_keep_at_most_two_sounding() {
        let mut m = Mixer::default();
        let long = pcm(&[0.1; 1000]);
        for i in 0..6 {
            let cue = if i % 2 == 0 { Cue::Tick } else { Cue::TickAlt };
            m.play(cue, long.clone(), 1.0);
        }
        let sounding = m.voices.iter().filter(|v| v.fade.is_none()).count();
        assert_eq!(sounding, Cue::Tick.max_voices());
        // The fading ones die within the cut fade, leaving only those two.
        let _ = mono(&mut m, CUT_FADE + 1);
        assert_eq!(m.voices.len(), Cue::Tick.max_voices());
        // Other cues are not affected by the tick limit.
        m.play(Cue::Open, long.clone(), 1.0);
        assert_eq!(m.voices.len(), 3);
    }

    #[test]
    fn the_voice_pool_is_bounded() {
        let mut m = Mixer::default();
        let long = pcm(&[0.01; 1000]);
        let cues = [Cue::Open, Cue::Close, Cue::Error, Cue::Chime, Cue::Launch];
        for i in 0..100 {
            m.play(cues[i % cues.len()], long.clone(), 1.0);
        }
        assert!(m.voices.len() <= MAX_VOICES * 2);
    }

    #[test]
    fn a_cut_fades_to_silence_without_a_jump() {
        let mut m = Mixer::default();
        m.play(Cue::Launch, pcm(&[0.5; 1000]), 1.0);
        let _ = mono(&mut m, 10);
        m.fade_all(CUT_FADE);
        let out = mono(&mut m, CUT_FADE + 10);
        let steps = out.windows(2).map(|w| (w[1] - w[0]).abs());
        assert!(steps.fold(0f32, f32::max) < 0.5 / CUT_FADE as f32 + 1e-6);
        assert!(out[CUT_FADE..].iter().all(|&s| s == 0.0));
        assert!(m.is_idle());
    }

    #[test]
    fn a_pile_up_never_clips() {
        let mut m = Mixer::default();
        let loud = pcm(&[0.9; 64]);
        for cue in [Cue::Open, Cue::Close, Cue::Error, Cue::Chime, Cue::Launch] {
            m.play(cue, loud.clone(), 1.0);
        }
        let out = mono(&mut m, 64);
        assert!(out.iter().all(|s| s.abs() <= 1.0));
        assert!(out[0] > 0.9);
        // Quiet signals pass untouched.
        assert_eq!(limit(0.3), 0.3);
        assert_eq!(limit(-0.9), -0.9);
    }
}
