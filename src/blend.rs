//! Crossfade between the end of one track and the start of the next.
//!
//! This module holds the mixing maths: the fade curves and a pure function
//! that sums two stereo streams under them. Nothing here touches threads,
//! sinks or librespot yet.
//!
//! The sum sits after librespot's normalisation and before the equalizer,
//! the visualiser tap and the limiter, so one equalizer shapes both tracks,
//! the visualisers show the blend, and the limiter catches the overlap's
//! peaks. Volume is applied later and never reaches this code.

use std::f64::consts::FRAC_PI_2;
use std::sync::LazyLock;

/// Steps in the quarter-sine table. A power of two keeps the index maths exact.
const STEPS: usize = 1024;

/// `sin` over a quarter turn, `STEPS + 1` entries from 0 to exactly 1.
///
/// The equal-power curve reads it forward for the incoming track and
/// backward for the outgoing one, so the mix loop makes no trig calls.
/// Linear interpolation between entries is accurate to about 1e-7.
static QUARTER_SINE: LazyLock<[f64; STEPS + 1]> = LazyLock::new(|| {
    let mut table = [0.0; STEPS + 1];
    for (index, entry) in table.iter_mut().enumerate() {
        *entry = (index as f64 / STEPS as f64 * FRAC_PI_2).sin();
    }
    // Pin the ends so a finished fade is exactly silent and exactly whole.
    table[0] = 0.0;
    table[STEPS] = 1.0;
    table
});

/// The shape of a crossfade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    /// Constant power for uncorrelated signals, which two different songs
    /// are. The amplitude sum of equal signals peaks at 1.414 (+3 dB) at the
    /// midpoint.
    EqualPower,
    /// Constant amplitude. Dips 3 dB at the midpoint for uncorrelated
    /// signals, which is inaudible in very short blends.
    Linear,
}

impl Curve {
    /// Gains for the outgoing and incoming tracks at `t`, where 0 is the
    /// start of the blend and 1 its end. `t` outside that range is clamped.
    pub fn gains(self, t: f64) -> (f64, f64) {
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        match self {
            Curve::EqualPower => (quarter_sine(1.0 - t), quarter_sine(t)),
            Curve::Linear => (1.0 - t, t),
        }
    }
}

/// `sin(x * pi / 2)` for `x` in 0..=1, read from the table.
fn quarter_sine(x: f64) -> f64 {
    if x >= 1.0 {
        // Interpolating up to the last entry need not round to exactly one.
        return 1.0;
    }
    let table = &*QUARTER_SINE;
    let position = x * STEPS as f64;
    let index = (position as usize).min(STEPS - 1);
    let fraction = position - index as f64;
    table[index] + (table[index + 1] - table[index]) * fraction
}

/// Where a blend is: the curve, its length and how far through it the next
/// frame is. A frame is one stereo pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phase {
    pub curve: Curve,
    /// Frames from the first blended frame to the first frame of the
    /// incoming track alone.
    pub length: usize,
    /// Frames already mixed.
    pub frame: usize,
}

impl Phase {
    pub fn new(curve: Curve, length: usize) -> Self {
        Self {
            curve,
            length,
            frame: 0,
        }
    }

    /// Whether the outgoing track is fully gone.
    pub fn is_done(&self) -> bool {
        self.frame >= self.length
    }

    /// Gains for the frame `offset` frames after the current one.
    fn gains_at(&self, offset: usize) -> (f64, f64) {
        if self.length == 0 {
            return (0.0, 1.0);
        }
        let t = (self.frame + offset) as f64 / self.length as f64;
        self.curve.gains(t)
    }
}

/// Sums interleaved stereo `outgoing` and `incoming` into `out` under the
/// fade at `phase`, and returns the phase after them.
///
/// All three slices hold the same number of frames: `out.len() / 2`. A short
/// input is read as silence past its end. Frames after the fade's end carry
/// the incoming track alone. Nothing is allocated.
pub fn mix(outgoing: &[f32], incoming: &[f32], phase: Phase, out: &mut [f64]) -> Phase {
    debug_assert!(out.len().is_multiple_of(2), "stereo frames only");
    let (pairs, _) = out.as_chunks_mut::<2>();
    let frames = pairs.len();
    for (offset, frame) in pairs.iter_mut().enumerate() {
        let (out_gain, in_gain) = phase.gains_at(offset);
        for (channel, sample) in frame.iter_mut().enumerate() {
            let index = offset * 2 + channel;
            let a = f64::from(outgoing.get(index).copied().unwrap_or(0.0));
            let b = f64::from(incoming.get(index).copied().unwrap_or(0.0));
            *sample = a * out_gain + b * in_gain;
        }
    }
    Phase {
        frame: phase.frame + frames,
        ..phase
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = 44_100;

    /// A deterministic white-noise source. Seeds give independent streams.
    fn noise(seed: u64, frames: usize) -> Vec<f32> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..frames * 2)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                // Uniform in -0.5..0.5.
                ((state >> 11) as f64 / (1u64 << 53) as f64 - 0.5) as f32
            })
            .collect()
    }

    fn rms(samples: &[f64]) -> f64 {
        (samples.iter().map(|s| s * s).sum::<f64>() / samples.len() as f64).sqrt()
    }

    fn mix_all(a: &[f32], b: &[f32], phase: Phase) -> Vec<f64> {
        let mut out = vec![0.0; a.len().max(b.len())];
        mix(a, b, phase, &mut out);
        out
    }

    /// Every table entry is sin of its angle, and the curve keeps constant
    /// power there.
    #[test]
    fn the_table_holds_a_quarter_sine() {
        for index in 0..=STEPS {
            let wanted = (index as f64 / STEPS as f64 * FRAC_PI_2).sin();
            assert!(
                (QUARTER_SINE[index] - wanted).abs() < 1e-15,
                "entry {index}"
            );
            let t = index as f64 / STEPS as f64;
            let (a, b) = Curve::EqualPower.gains(t);
            assert!(
                (a * a + b * b - 1.0).abs() < 1e-6,
                "power at entry {index} is {}",
                a * a + b * b
            );
        }
    }

    /// Power stays constant between entries too, where interpolation works.
    #[test]
    fn equal_power_holds_between_entries() {
        let points = 100_003;
        for step in 0..=points {
            let t = step as f64 / points as f64;
            let (a, b) = Curve::EqualPower.gains(t);
            assert!((a * a + b * b - 1.0).abs() < 1e-6, "power at t = {t}");
        }
    }

    /// A fade starts and ends exactly, with no leftover of either track.
    #[test]
    fn both_curves_end_exactly() {
        for curve in [Curve::EqualPower, Curve::Linear] {
            assert_eq!(curve.gains(0.0), (1.0, 0.0), "{curve:?} at the start");
            assert_eq!(curve.gains(1.0), (0.0, 1.0), "{curve:?} at the end");
            assert_eq!(curve.gains(-0.5), (1.0, 0.0), "{curve:?} before it");
            assert_eq!(curve.gains(1.5), (0.0, 1.0), "{curve:?} after it");
            assert_eq!(curve.gains(f64::NAN), (1.0, 0.0), "{curve:?} on NaN");
        }
    }

    /// The outgoing track only falls and the incoming one only rises.
    #[test]
    fn both_curves_are_monotonic() {
        for curve in [Curve::EqualPower, Curve::Linear] {
            let mut last = curve.gains(0.0);
            for step in 1..=10_000 {
                let now = curve.gains(step as f64 / 10_000.0);
                assert!(now.0 <= last.0, "{curve:?} outgoing rose at step {step}");
                assert!(now.1 >= last.1, "{curve:?} incoming fell at step {step}");
                last = now;
            }
        }
    }

    /// The two curves are mirror images: the incoming gain at t is the
    /// outgoing gain at 1 - t.
    #[test]
    fn both_curves_are_symmetric() {
        for curve in [Curve::EqualPower, Curve::Linear] {
            for step in 0..=1000 {
                let t = step as f64 / 1000.0;
                let (a, _) = curve.gains(t);
                let (_, b) = curve.gains(1.0 - t);
                assert!((a - b).abs() < 1e-12, "{curve:?} at t = {t}");
            }
        }
    }

    /// Full scale on both lanes gives back the curve's sum, peaking at the
    /// square root of two for equal power and flat at one for linear.
    #[test]
    fn dc_on_both_lanes_draws_the_curve() {
        let length = RATE;
        let ones = vec![1.0f32; length * 2];

        let out = mix_all(&ones, &ones, Phase::new(Curve::EqualPower, length));
        for (frame, pair) in out.chunks(2).enumerate() {
            let (a, b) = Curve::EqualPower.gains(frame as f64 / length as f64);
            assert_eq!(pair, [a + b, a + b], "frame {frame}");
        }
        let peak = out.iter().copied().fold(0.0, f64::max);
        assert!(
            (peak - 2f64.sqrt()).abs() < 1e-6,
            "equal power peaks at +3 dB, got {peak}"
        );

        let out = mix_all(&ones, &ones, Phase::new(Curve::Linear, length));
        assert!(
            out.iter().all(|sample| (sample - 1.0).abs() < 1e-12),
            "linear keeps correlated signals flat"
        );
    }

    /// Two unrelated songs keep their loudness through an equal-power blend.
    #[test]
    fn unrelated_noise_keeps_its_loudness() {
        let length = RATE * 2;
        let a = noise(1, length);
        let b = noise(2, length);
        let level = rms(&a.iter().map(|&s| f64::from(s)).collect::<Vec<_>>());
        let out = mix_all(&a, &b, Phase::new(Curve::EqualPower, length));
        // Tenth-of-a-second windows across the whole blend.
        for (window, samples) in out.chunks(RATE / 10 * 2).enumerate() {
            let db = 20.0 * (rms(samples) / level).log10();
            assert!(db.abs() < 0.5, "window {window} is {db:+.2} dB off");
        }
    }

    /// A tone fading into silence follows the curve sample for sample, on
    /// both channels and from either side.
    #[test]
    fn a_tone_against_silence_follows_the_curve() {
        let length = 4410;
        let tone: Vec<f32> = (0..length)
            .flat_map(|frame| {
                let s = (frame as f64 * 2.0 * std::f64::consts::PI * 1000.0 / RATE as f64).sin();
                [s as f32, (s * 0.5) as f32]
            })
            .collect();
        let silence = vec![0.0f32; length * 2];
        let phase = Phase::new(Curve::EqualPower, length);

        let out = mix_all(&tone, &silence, phase);
        for (frame, pair) in out.chunks(2).enumerate() {
            let (gain, _) = Curve::EqualPower.gains(frame as f64 / length as f64);
            assert_eq!(pair[0], f64::from(tone[frame * 2]) * gain, "left {frame}");
            assert_eq!(
                pair[1],
                f64::from(tone[frame * 2 + 1]) * gain,
                "right {frame}"
            );
        }

        let out = mix_all(&silence, &tone, phase);
        for (frame, pair) in out.chunks(2).enumerate() {
            let (_, gain) = Curve::EqualPower.gains(frame as f64 / length as f64);
            assert_eq!(pair[0], f64::from(tone[frame * 2]) * gain, "left {frame}");
            assert_eq!(
                pair[1],
                f64::from(tone[frame * 2 + 1]) * gain,
                "right {frame}"
            );
        }
    }

    /// Mixing in pieces gives exactly what mixing at once gives, so the
    /// feeder may hand over any block size.
    #[test]
    fn blocks_join_seamlessly() {
        let length = 3000;
        let a = noise(3, length + 500);
        let b = noise(4, length + 500);
        let whole = mix_all(&a, &b, Phase::new(Curve::EqualPower, length));

        let mut pieces = vec![0.0; whole.len()];
        let mut phase = Phase::new(Curve::EqualPower, length);
        let mut start = 0;
        for frames in [1, 7, 256, 1000, 1, 2000, 235].into_iter().cycle() {
            if start >= whole.len() {
                break;
            }
            let end = (start + frames * 2).min(whole.len());
            phase = mix(
                &a[start..end],
                &b[start..end],
                phase,
                &mut pieces[start..end],
            );
            start = end;
        }
        assert_eq!(pieces, whole);
        assert_eq!(phase.frame, length + 500);
        assert!(phase.is_done());
    }

    /// Past its length the blend is the incoming track alone, bit for bit.
    #[test]
    fn after_the_fade_only_the_incoming_track_remains() {
        let length = 100;
        let a = noise(5, length * 2);
        let b = noise(6, length * 2);
        let out = mix_all(&a, &b, Phase::new(Curve::EqualPower, length));
        for (index, sample) in out.iter().enumerate().skip(length * 2) {
            assert_eq!(*sample, f64::from(b[index]), "sample {index}");
        }
        // And the first frame is the outgoing track alone.
        assert_eq!(out[..2], [f64::from(a[0]), f64::from(a[1])]);
    }

    /// A zero-length blend is a plain cut to the incoming track.
    #[test]
    fn a_zero_length_blend_is_a_cut() {
        let a = noise(7, 10);
        let b = noise(8, 10);
        let out = mix_all(&a, &b, Phase::new(Curve::Linear, 0));
        let wanted: Vec<f64> = b.iter().map(|&s| f64::from(s)).collect();
        assert_eq!(out, wanted);
    }

    /// A lane that runs short is read as silence, never past its end.
    #[test]
    fn a_short_lane_reads_as_silence() {
        let a = vec![1.0f32; 4];
        let b = vec![1.0f32; 8];
        let mut out = vec![9.0; 8];
        mix(&a, &b, Phase::new(Curve::Linear, 4), &mut out);
        assert_eq!(out, [1.0, 1.0, 1.0, 1.0, 0.5, 0.5, 0.75, 0.75]);
    }
}
