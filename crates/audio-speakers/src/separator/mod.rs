//! VoxLock v2 (Apache-2.0, see NOTICE): lifts one voice out of several, streaming. It learns the
//! voice from 3 s of that voice alone, then hears 40 ms per run with its memory carried over.

mod runner;

use std::{collections::VecDeque, path::Path, sync::Arc};

use openlang_core::{Result, ports::*};

use crate::{
    module::{File, Kind, Module, failed},
    priority,
};
use runner::{Model, Runner};

pub struct Separator;

/// Audio the model learns a voice from: 3 s.
const ENROLLMENT: usize = 3 * openlang_core::domain::SPEECH_RATE;
/// Short-time Fourier frames: 512 samples every 128, centred by mirroring 256 at the start.
const FFT: usize = 512;
const HOP: usize = 128;
const PAD: usize = FFT / 2;
/// Frames per run, the model's own step: 40 ms.
const FRAMES: usize = 5;
const ADVANCE: usize = FRAMES * HOP;
const RUN: usize = ADVANCE - HOP + FFT;
/// The model's voice comes out inverted and twice as loud as in the mix (measured).
const GAIN: f32 = -0.5;
/// How late the lifted voice comes out, in samples: a sample waits for its last run.
const DELAY: usize = RUN;

const ENROLL: File = File {
    name: "voxlock-v2-enroll.onnx",
    url: "https://huggingface.co/arbazsiddiqui/voxlock/resolve/1df3074af3359070ec1c08d9627f3a28d711b9b9/onnx/v2/enroll.onnx",
    bytes: 21_023_799,
    sha256: "81f305c9b7a32f13d1401f53bb4c6301826a607c9e807e60912f36ef1b9fae29",
};
const CHUNK: File = File {
    name: "voxlock-v2-chunk-int8.onnx",
    url: "https://huggingface.co/arbazsiddiqui/voxlock/resolve/1df3074af3359070ec1c08d9627f3a28d711b9b9/onnx/v2/chunk_int8.onnx",
    bytes: 56_560_589,
    sha256: "c50ffdc8d723fd4f91cb08889f3d0143491f95967b705f35c444a0b4afe88172",
};

impl Kind for Separator {
    const ID: &'static str = "voxlock";
    const NAME: &'static str = "Voice separation";
    const SUMMARY: &'static str = "Lifts each voice out when two talk at once, on this computer.";
    const FILES: &'static [File] = &[ENROLL, CHUNK];
    type Loaded = Model;

    fn load(directory: &Path) -> Result<Arc<Model>> {
        let model = Arc::new(Model::load(
            &ENROLL.path(directory),
            &CHUNK.path(directory),
        )?);
        // Not live lifting: the loading thread keeps its priority.
        let learnt = Lift::new(&model, &[0.0; ENROLLMENT], Thread::Keep)?;
        let fork = Lift::with(learnt.runner.fork(&model)?, &model, Thread::Keep);
        for mut warm in [learnt, fork] {
            warm.extract(&[0.0; 2 * ADVANCE], &mut Vec::new())?;
        }
        Ok(model)
    }
}

impl VoiceSeparator for Module<Separator> {
    fn warm(&self) -> Result<Warm> {
        Ok(Box::new(self.loaded()?))
    }
    /// `target` is 16 kHz mono of the wanted voice alone; its loudest 3 s are learnt.
    fn open(&self, target: &[f32]) -> Result<Box<dyn SeparatorSession>> {
        Ok(Box::new(Lift::new(&self.loaded()?, target, Thread::Raise)?))
    }
}

/// What the first `extract` does to the thread it runs on: live lifting raises it to keep up.
#[derive(PartialEq)]
enum Thread {
    Raise,
    Keep,
}

struct Lift {
    runner: Runner,
    /// Kept loaded while this lifts; a fork runs on its other chunk session.
    model: Arc<Model>,
    window: Vec<f32>,
    /// The mirrored start and the samples not run yet.
    heard: Vec<f32>,
    started: bool,
    frames: Vec<f32>,
    /// Frames added up, and the windows under them, for the samples not finished yet.
    sum: Vec<f32>,
    weight: Vec<f32>,
    skip: usize,
    ready: VecDeque<f32>,
    thread: Thread,
}

impl Lift {
    fn new(model: &Arc<Model>, target: &[f32], thread: Thread) -> Result<Self> {
        Ok(Self::with(model.learn(loudest(target)?)?, model, thread))
    }

    fn with(runner: Runner, model: &Arc<Model>, thread: Thread) -> Self {
        let hann = |i: usize| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos();
        Self {
            runner,
            model: model.clone(),
            window: (0..FFT).map(|i| hann(i).powi(2)).collect(),
            heard: Vec::with_capacity(RUN + ADVANCE),
            started: false,
            frames: Vec::with_capacity(FRAMES * FFT),
            sum: vec![0.0; RUN],
            weight: vec![0.0; RUN],
            skip: PAD,
            ready: VecDeque::from(vec![0.0; DELAY]),
            thread,
        }
    }

    fn run(&mut self) -> Result<()> {
        self.frames.clear();
        self.runner.run(&self.heard[..RUN], &mut self.frames)?;
        if self.frames.len() != FRAMES * FFT {
            return Err(failed(format!("separation answered {}", self.frames.len())));
        }
        for (f, frame) in self.frames.chunks(FFT).enumerate() {
            let at = f * HOP;
            for (i, (v, w)) in frame.iter().zip(&self.window).enumerate() {
                self.sum[at + i] += v;
                self.weight[at + i] += w;
            }
        }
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
    fn extract(&mut self, samples: &[f32], voice: &mut Vec<f32>) -> Result<()> {
        if self.thread == Thread::Raise {
            priority::raise();
            self.thread = Thread::Keep;
        }
        self.heard.extend_from_slice(samples);
        if !self.started && self.heard.len() > PAD {
            let mirror: Vec<f32> = self.heard[1..=PAD].iter().rev().copied().collect();
            self.heard.splice(0..0, mirror);
            self.started = true;
        }
        while self.started && self.heard.len() >= RUN {
            self.run()?;
        }
        voice.extend((0..samples.len()).map(|_| self.ready.pop_front().unwrap_or(0.0)));
        Ok(())
    }

    fn delay(&self) -> usize {
        DELAY
    }

    fn fork(&self) -> Result<Box<dyn SeparatorSession>> {
        let runner = self.runner.fork(&self.model)?;
        Ok(Box::new(Lift::with(runner, &self.model, Thread::Raise)))
    }
}
