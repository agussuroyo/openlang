//! VoxLock v2 (Apache-2.0, see NOTICE): lifts one voice out of several, streaming. It learns the
//! voice from 3 s of that voice alone, then hears 400 ms per run with its memory carried over.

use std::{collections::VecDeque, path::Path, sync::Arc};

use openlang_core::{Result, ports::*};
use tract_onnx::prelude::*;

use crate::module::{File, Kind, Module, Plan, failed, fill, load, numbers};

pub struct Separator;

#[derive(Clone)]
pub struct Loaded {
    enroll: Plan,
    chunk: Plan,
}

/// Audio the model learns a voice from: 3 s.
const ENROLLMENT: usize = 48_000;
/// Short-time Fourier frames: 512 samples every 128, centred by mirroring 256 at the start.
const FFT: usize = 512;
const HOP: usize = 128;
const PAD: usize = FFT / 2;
/// Frames per run: 400 ms. One voice costs about 0.72 of one M1 Pro core (measured).
const FRAMES: usize = 50;
const ADVANCE: usize = FRAMES * HOP;
const RUN: usize = ADVANCE - HOP + FFT;
/// The model's voice comes out inverted and twice as loud as in the mix (measured).
const GAIN: f32 = -0.5;
/// How late the lifted voice comes out, in samples: a sample waits for its last run.
const DELAY: usize = RUN;
const STATE: [usize; 3] = [6, 32, 256];

impl Kind for Separator {
    const ID: &'static str = "voxlock";
    const NAME: &'static str = "Voice separation";
    const SUMMARY: &'static str = "Lifts each voice out when two talk at once, on this computer.";
    const FILES: &'static [File] = &[
        File {
            name: "voxlock-v2-enroll.onnx",
            url: "https://huggingface.co/arbazsiddiqui/voxlock/resolve/1df3074af3359070ec1c08d9627f3a28d711b9b9/onnx/v2/enroll.onnx",
            bytes: 21_023_799,
            sha256: "81f305c9b7a32f13d1401f53bb4c6301826a607c9e807e60912f36ef1b9fae29",
        },
        File {
            name: "voxlock-v2-chunk-fp16.onnx",
            url: "https://huggingface.co/arbazsiddiqui/voxlock/resolve/1df3074af3359070ec1c08d9627f3a28d711b9b9/onnx/v2/chunk_fp16.onnx",
            bytes: 38_947_947,
            sha256: "c4850d3bff7cacfed360ef4708a448ced1b6bf0eb43aff06e764099c9db02e3b",
        },
    ];
    type Loaded = Loaded;

    fn load(directory: &Path) -> Result<Loaded> {
        let enroll = load(&Self::FILES[0].path(directory), &[&[1, ENROLLMENT]])?;
        let chunk = load(
            &Self::FILES[1].path(directory),
            &[
                &[1, RUN],
                &[257, 376],
                &[32, 2, 64, 298],
                &[32, 2, 298, 64],
                &STATE,
                &STATE,
            ],
        )?;
        let loaded = Loaded { enroll, chunk };
        Lift::new(&loaded, &[0.0; ENROLLMENT])?.extract(&[0.0; 2 * ADVANCE])?;
        Ok(loaded)
    }
}

impl VoiceSeparator for Module<Separator> {
    /// `target` is 16 kHz mono of the wanted voice alone; its loudest 3 s are learnt.
    fn open(&self, target: &[f32]) -> Result<Box<dyn SeparatorSession>> {
        Ok(Box::new(Lift::new(&self.loaded()?, target)?))
    }
}

struct Lift {
    chunk: Plan,
    /// What the model learnt about the voice, then its memory.
    voice: [TValue; 3],
    memory: [TValue; 2],
    input: Arc<Tensor>,
    window: Vec<f32>,
    /// The mirrored start and the samples not run yet.
    heard: Vec<f32>,
    started: bool,
    /// Frames added up, and the windows under them, for the samples not finished yet.
    sum: Vec<f32>,
    weight: Vec<f32>,
    skip: usize,
    ready: VecDeque<f32>,
}

impl Lift {
    fn new(loaded: &Loaded, target: &[f32]) -> Result<Self> {
        let enrollment = Tensor::from_shape(&[1, ENROLLMENT], &loudest(target)?).map_err(failed)?;
        let voice = loaded
            .enroll
            .run(tvec!(enrollment.into()))
            .map_err(failed)?;
        let voice = <[TValue; 3]>::try_from(voice.into_vec())
            .map_err(|v| failed(format!("enrollment gave {} outputs", v.len())))?;
        let zero = || Tensor::zero::<f32>(&STATE).map_err(failed);
        let hann = |i: usize| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos();
        Ok(Self {
            chunk: loaded.chunk.clone(),
            voice,
            memory: [zero()?.into(), zero()?.into()],
            input: Arc::new(Tensor::zero::<f32>(&[1, RUN]).map_err(failed)?),
            window: (0..FFT).map(|i| hann(i).powi(2)).collect(),
            heard: Vec::with_capacity(RUN + ADVANCE),
            started: false,
            sum: vec![0.0; RUN],
            weight: vec![0.0; RUN],
            skip: PAD,
            ready: VecDeque::from(vec![0.0; DELAY]),
        })
    }

    fn run(&mut self) -> Result<()> {
        fill(&mut self.input, |input| {
            input.copy_from_slice(&self.heard[..RUN])
        })?;
        let [a, b, c] = &self.voice;
        let [h, m] = &self.memory;
        let inputs = tvec!(
            TValue::from_const(self.input.clone()),
            a.clone(),
            b.clone(),
            c.clone(),
            h.clone(),
            m.clone()
        );
        let outputs = self.chunk.run(inputs).map_err(failed)?;
        let frames = numbers(&outputs, 0)?;
        if frames.len() != FRAMES * FFT || outputs.len() < 3 {
            return Err(failed(format!("separation answered {}", frames.len())));
        }
        for (f, frame) in frames.chunks(FFT).enumerate() {
            let at = f * HOP;
            for (i, (v, w)) in frame.iter().zip(&self.window).enumerate() {
                self.sum[at + i] += v;
                self.weight[at + i] += w;
            }
        }
        self.memory = [outputs[1].clone(), outputs[2].clone()];
        self.finish_advance();
        self.heard.drain(..ADVANCE);
        Ok(())
    }

    /// The first `ADVANCE` samples get no more frames: they are ready.
    fn finish_advance(&mut self) {
        for (s, w) in self.sum[..ADVANCE].iter().zip(&self.weight) {
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            let w = if *w > 1e-11 { *w } else { 1.0 };
            self.ready.push_back(GAIN * s / w);
        }
        for buffer in [&mut self.sum, &mut self.weight] {
            buffer.copy_within(ADVANCE.., 0);
            buffer[RUN - ADVANCE..].fill(0.0);
        }
    }
}

/// The loudest 3 s of `target`, repeated when shorter.
fn loudest(target: &[f32]) -> Result<Vec<f32>> {
    if target.len() < FFT {
        return Err(failed("a voice to lift needs some audio of it alone"));
    }
    if target.len() <= ENROLLMENT {
        return Ok(target.iter().cycle().take(ENROLLMENT).copied().collect());
    }
    const STEP: usize = 160;
    let energy: Vec<f32> = target
        .chunks(STEP)
        .map(|c| c.iter().map(|s| s * s).sum())
        .collect();
    let span = ENROLLMENT / STEP;
    let mut best = (0, f32::MIN);
    let mut running: f32 = energy[..span].iter().sum();
    for start in 0..=energy.len().saturating_sub(span + 1) {
        if running > best.1 {
            best = (start, running);
        }
        running += energy.get(start + span).unwrap_or(&0.0) - energy[start];
    }
    let start = (best.0 * STEP).min(target.len() - ENROLLMENT);
    Ok(target[start..start + ENROLLMENT].to_vec())
}

impl SeparatorSession for Lift {
    /// Comes out `DELAY` samples late: the first `DELAY` are silence.
    fn extract(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        self.heard.extend_from_slice(samples);
        if !self.started && self.heard.len() > PAD {
            let mirror: Vec<f32> = self.heard[1..=PAD].iter().rev().copied().collect();
            self.heard.splice(0..0, mirror);
            self.started = true;
        }
        while self.started && self.heard.len() >= RUN {
            self.run()?;
        }
        Ok((0..samples.len())
            .map(|_| self.ready.pop_front().unwrap_or(0.0))
            .collect())
    }

    fn delay(&self) -> usize {
        DELAY
    }
}
