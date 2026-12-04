//! Converts the input clock into bounded 24 kHz mono PCM.

use std::collections::VecDeque;

pub(super) const RATE: f64 = 24_000.0;
pub(super) const FRAME: usize = 480;
/// Older speech is useless to a live call: keep at most one second waiting.
const MIC_MAX: usize = 24_000;

/// Microphone samples brought to 24 kHz by linear interpolation, carried across callbacks.
pub(super) struct Mic {
    step: f64,
    pos: f64,
    last: f32,
    pending: VecDeque<i16>,
}

impl Mic {
    pub(super) fn new(rate: f64) -> Self {
        Self {
            step: rate / RATE,
            pos: 1.0,
            last: 0.0,
            pending: VecDeque::new(),
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "positions are small and samples are clamped to the i16 range"
    )]
    pub(super) fn push(&mut self, input: &[f32]) {
        let last = self.last;
        let at = |i: usize| {
            if i == 0 {
                last
            } else {
                input.get(i - 1).copied().unwrap_or(0.0)
            }
        };
        let len = input.len() + 1;
        while self.pos + 1.0 < len as f64 {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            let s = at(i) * (1.0 - frac) + at(i + 1) * frac;
            if self.pending.len() == MIC_MAX {
                self.pending.pop_front();
            }
            self.pending.push_back((s.clamp(-1.0, 1.0) * 32767.0) as i16);
            self.pos += self.step;
        }
        self.pos -= input.len() as f64;
        if let Some(last) = input.last() {
            self.last = *last;
        }
    }

    /// Whole frames of waiting audio, up to 1 s, as little-endian bytes.
    pub(super) fn take(&mut self) -> Vec<u8> {
        let n = self.pending.len().min(MIC_MAX) / FRAME * FRAME;
        self.pending.drain(..n).flat_map(i16::to_le_bytes).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{FRAME, MIC_MAX, Mic};

    #[test]
    fn microphone_audio_is_halved_from_48_khz_and_sent_in_whole_frames() {
        let mut mic = Mic::new(48_000.0);
        mic.push(&vec![0.5; 2048]);
        mic.push(&vec![0.5; 2048]);
        // 4096 samples at 48 kHz are 2048 at 24 kHz, give or take the carried position.
        let n = mic.pending.len();
        assert!((2046..=2048).contains(&n), "{n}");
        let bytes = mic.take();
        assert_eq!(bytes.len(), n / FRAME * FRAME * 2);
        assert_eq!(&bytes[2..4], &16383i16.to_le_bytes());
        assert_eq!(mic.pending.len(), n % FRAME);
    }

    #[test]
    fn a_stalled_hub_keeps_only_the_newest_second() {
        let mut mic = Mic::new(24_000.0);
        mic.push(&vec![0.1; MIC_MAX]);
        mic.push(&vec![-0.1; FRAME]);
        assert_eq!(mic.pending.len(), MIC_MAX);
        assert!(mic.pending.back().is_some_and(|s| *s < 0));
    }
}

