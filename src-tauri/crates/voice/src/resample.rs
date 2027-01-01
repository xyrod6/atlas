//! From the microphone's sample rate to the 16 kHz that the models were trained on.

use rubato::{FftFixedIn, Resampler as _};

use crate::SAMPLE_RATE;

pub struct Resampler {
    /// None when the microphone runs at 16 kHz itself.
    inner: Option<FftFixedIn<f32>>,
    /// Input that does not fill a block yet.
    rest: Vec<f32>,
}

impl Resampler {
    pub fn new(from: usize) -> Result<Self, String> {
        let inner = if from == SAMPLE_RATE {
            None
        } else if from == 0 {
            return Err("it has no sample rate".into());
        } else {
            // 10 ms at a time.
            let block = (from / 100).max(1);
            let inner =
                FftFixedIn::new(from, SAMPLE_RATE, block, 2, 1).map_err(|e| e.to_string())?;
            Some(inner)
        };
        Ok(Self {
            inner,
            rest: Vec::new(),
        })
    }

    /// The next samples at 16 kHz. What does not fill a block waits for the next call.
    pub fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        let Some(inner) = &mut self.inner else {
            return samples.to_vec();
        };
        self.rest.extend_from_slice(samples);
        let mut out = Vec::new();
        let mut used = 0;
        loop {
            let need = inner.input_frames_next();
            let Some(block) = self.rest.get(used..used + need) else {
                break;
            };
            // The block has the length that was asked for, which is all that can go wrong.
            if let Ok(channels) = inner.process(&[block], None) {
                out.extend_from_slice(&channels[0]);
            }
            used += need;
        }
        self.rest.drain(..used);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn tone(rate: usize, seconds: f32, hertz: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|i| (i as f32 * hertz * std::f32::consts::TAU / rate as f32).sin())
            .collect()
    }

    fn crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count()
    }

    #[test]
    fn a_tone_keeps_its_length_pitch_and_level() {
        for rate in [8_000, 16_000, 24_000, 44_100, 48_000, 96_000] {
            let out = Resampler::new(rate).unwrap().push(&tone(rate, 1.0, 440.0));
            assert!(
                (15_500..=16_000).contains(&out.len()),
                "{rate}: {}",
                out.len()
            );
            let middle = &out[2_000..14_000];
            let pitch = crossings(middle) as f32 / 2.0 / 0.75;
            assert!((pitch - 440.0).abs() < 3.0, "{rate}: {pitch} Hz");
            let peak = middle.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!((0.95..1.05).contains(&peak), "{rate}: peak {peak}");
        }
    }

    #[test]
    fn what_the_target_rate_cannot_hold_is_filtered_out() {
        // 10 kHz would come back as 6 kHz.
        let out = Resampler::new(48_000)
            .unwrap()
            .push(&tone(48_000, 1.0, 10_000.0));
        let peak = out[2_000..14_000]
            .iter()
            .fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(peak < 0.01, "{peak}");
    }

    #[test]
    fn a_device_without_a_rate_is_refused() {
        assert!(Resampler::new(0).is_err());
    }

    proptest! {
        /// However the device cuts its sound into pieces, the result is the same.
        #[test]
        fn the_size_of_the_pieces_does_not_matter(
            rate in prop::sample::select(vec![16_000_usize, 44_100, 48_000]),
            cuts in prop::collection::vec(1_usize..3_000, 1..20),
        ) {
            let sound = tone(rate, 0.5, 300.0);
            let whole = Resampler::new(rate).unwrap().push(&sound);
            let mut resampler = Resampler::new(rate).unwrap();
            let mut pieces = Vec::new();
            let mut at = 0;
            for cut in cuts.iter().cycle() {
                let end = (at + cut).min(sound.len());
                pieces.extend(resampler.push(&sound[at..end]));
                at = end;
                if at == sound.len() {
                    break;
                }
            }
            prop_assert_eq!(whole, pieces);
        }
    }
}
