//! Kaldi log mel filter bank at 16 kHz, as speaker models are trained on: 25 ms frames every
//! 10 ms, DC removed, pre-emphasis 0.97, Povey window, 80 mel bins from 20 Hz to 8 kHz.

use std::sync::Arc;

use rustfft::{Fft, FftPlanner, num_complex::Complex};

pub const BINS: usize = 80;
const LENGTH: usize = 400;
const SHIFT: usize = 160;
const FFT: usize = 512;
const RATE: f32 = openlang_core::domain::SPEECH_RATE as f32;
const LOW_HZ: f32 = 20.0;
const PREEMPHASIS: f32 = 0.97;

/// One mel bin: the first spectrum line it covers and the weight of each line from there.
struct Bin {
    first: usize,
    weights: Vec<f32>,
}

pub struct Fbank {
    window: Vec<f32>,
    bins: Vec<Bin>,
    fft: Arc<dyn Fft<f32>>,
    frame: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    power: Vec<f32>,
}

fn mel(hz: f32) -> f32 {
    1127.0 * (1.0 + hz / 700.0).ln()
}

fn mel_bins() -> Vec<Bin> {
    let (low, high) = (mel(LOW_HZ), mel(RATE / 2.0));
    let step = (high - low) / (BINS + 1) as f32;
    (0..BINS)
        .map(|b| {
            let (left, center, right) = (
                low + b as f32 * step,
                low + (b + 1) as f32 * step,
                low + (b + 2) as f32 * step,
            );
            let weight = |line: usize| {
                let m = mel(line as f32 * RATE / FFT as f32);
                if m <= left || m >= right {
                    0.0
                } else if m <= center {
                    (m - left) / (center - left)
                } else {
                    (right - m) / (right - center)
                }
            };
            let lines = 0..FFT / 2;
            let first = lines.clone().find(|&l| weight(l) > 0.0).unwrap_or(0);
            let last = lines.rev().find(|&l| weight(l) > 0.0).unwrap_or(first);
            Bin {
                first,
                weights: (first..=last).map(weight).collect(),
            }
        })
        .collect()
}

impl Fbank {
    pub fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT);
        let povey = |i: usize| {
            let hann = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (LENGTH - 1) as f32).cos();
            hann.powf(0.85)
        };
        Self {
            window: (0..LENGTH).map(povey).collect(),
            bins: mel_bins(),
            scratch: vec![Complex::default(); fft.get_inplace_scratch_len()],
            fft,
            frame: vec![0.0; LENGTH],
            spectrum: vec![Complex::default(); FFT],
            power: vec![0.0; FFT / 2],
        }
    }

    /// Frames that fit whole in `samples`.
    pub fn frames(samples: usize) -> usize {
        if samples < LENGTH {
            return 0;
        }
        1 + (samples - LENGTH) / SHIFT
    }

    /// Replaces `out` with `frames(samples.len())` rows of `BINS` values each.
    pub fn compute(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        out.clear();
        for f in 0..Self::frames(samples.len()) {
            self.frame
                .copy_from_slice(&samples[f * SHIFT..f * SHIFT + LENGTH]);
            self.row(out);
        }
    }

    fn row(&mut self, out: &mut Vec<f32>) {
        let mean = self.frame.iter().sum::<f32>() / LENGTH as f32;
        self.frame.iter_mut().for_each(|s| *s -= mean);
        for i in (1..LENGTH).rev() {
            self.frame[i] -= PREEMPHASIS * self.frame[i - 1];
        }
        self.frame[0] -= PREEMPHASIS * self.frame[0];
        self.spectrum.fill(Complex::default());
        for ((c, s), w) in self.spectrum.iter_mut().zip(&self.frame).zip(&self.window) {
            c.re = s * w;
        }
        self.fft
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);
        for (p, c) in self.power.iter_mut().zip(&self.spectrum) {
            *p = c.norm_sqr();
        }
        out.extend(self.bins.iter().map(|bin| {
            let lines = &self.power[bin.first..bin.first + bin.weights.len()];
            let energy: f32 = lines.iter().zip(&bin.weights).map(|(p, w)| p * w).sum();
            energy.max(f32::EPSILON).ln()
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference rows from kaldi-native-fbank 1.20 with the same options and no dither.
    #[test]
    fn matches_kaldi() {
        use std::f32::consts::TAU;
        let samples: Vec<f32> = (0..1600)
            .map(|i| {
                let t = i as f32 / RATE;
                let noise = ((i * 7919) % 1000) as f32 / 1000.0 - 0.5;
                0.3 * (TAU * 440.0 * t).sin() + 0.1 * (TAU * 1234.5 * t).sin() + 0.05 * noise
            })
            .collect();
        let mut out = Vec::new();
        Fbank::new().compute(&samples, &mut out);
        assert_eq!(out.len(), 8 * BINS);
        let kaldi = [
            (0, [-12.3434, -12.6984, -5.5743, -8.0118, -0.6913]),
            (7, [-11.5614, -10.0818, -5.5369, -5.845, -0.6603]),
        ];
        for (frame, expected) in kaldi {
            for (bin, value) in [0, 1, 10, 40, 79].into_iter().zip(expected) {
                let got = out[frame * BINS + bin];
                assert!(
                    (got - value).abs() < 0.01,
                    "{frame}/{bin}: {got} vs {value}"
                );
            }
        }
    }
}
