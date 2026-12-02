//! pyannote segmentation 3.0 (MIT), as exported by sherpa-onnx: who of up to three local
//! speakers talks in each frame of a 5 s window, including two at once.

use std::{path::Path, sync::Arc};

use openlang_core::{Result, domain::SPEECH_RATE, ports::*};
use tract_onnx::prelude::*;

use crate::module::{File, Kind, Module, Plan, failed, fill, load, numbers};

pub struct Overlap;

/// The model hears 5 s at a time: half the cost of its own 10 s, and overlap is heard as well.
const WINDOW: usize = SPEECH_RATE * 5;
/// Frames answered per window, one every `STEP` samples.
const FRAMES: usize = 293;
const STEP: usize = 270;
/// Powerset classes: nobody, each speaker alone, then each pair.
const CLASSES: [&[usize]; 7] = [&[], &[0], &[1], &[2], &[0, 1], &[0, 2], &[1, 2]];

const MODEL: File = File {
    name: "pyannote-segmentation-3.0.onnx",
    url: "https://huggingface.co/csukuangfj/sherpa-onnx-pyannote-segmentation-3-0/resolve/9403a6902bb58e3d5ae8c7e77c3422de279db2e0/model.onnx",
    bytes: 5_992_913,
    sha256: "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
};

impl Kind for Overlap {
    const ID: &'static str = "pyannote-segmentation";
    const NAME: &'static str = "Overlapping voices";
    const SUMMARY: &'static str = "Hears when two people talk at once, on this computer.";
    const FILES: &'static [File] = &[MODEL];
    type Loaded = TypedRunnableModel;

    fn load(directory: &Path) -> Result<Plan> {
        let plan = load(&MODEL.path(directory), &[&[1, 1, WINDOW]])?;
        Listen::new(plan.clone())?.activity(&[0.0; WINDOW])?;
        Ok(plan)
    }
}

impl OverlapDetector for Module<Overlap> {
    fn open(&self) -> Result<Box<dyn OverlapSession>> {
        Ok(Box::new(Listen::new(self.loaded()?)?))
    }
}

struct Listen {
    plan: Plan,
    input: Arc<Tensor>,
}

impl Listen {
    fn new(plan: Plan) -> Result<Self> {
        Ok(Self {
            plan,
            input: Arc::new(Tensor::zero::<f32>(&[1, 1, WINDOW]).map_err(failed)?),
        })
    }

    fn window(&mut self, samples: &[f32], out: &mut Vec<[f32; OVERLAP_SPEAKERS]>) -> Result<()> {
        fill(&mut self.input, |input| {
            input[..samples.len()].copy_from_slice(samples);
            input[samples.len()..].fill(0.0);
        })?;
        let outputs = self
            .plan
            .run(tvec!(TValue::from_const(self.input.clone())))
            .map_err(failed)?;
        let classes = numbers(&outputs, 0)?;
        if classes.len() != FRAMES * CLASSES.len() {
            return Err(failed(format!("overlap model answered {}", classes.len())));
        }
        let frames = samples.len().div_ceil(STEP).min(FRAMES);
        out.extend(classes.chunks(CLASSES.len()).take(frames).map(speakers));
        Ok(())
    }
}

/// The model answers log chances of each class; a speaker talks in every class that holds them.
fn speakers(classes: &[f32]) -> [f32; OVERLAP_SPEAKERS] {
    let mut chance = [0.0; OVERLAP_SPEAKERS];
    for (log, members) in classes.iter().zip(CLASSES) {
        members.iter().for_each(|&s| chance[s] += log.exp());
    }
    chance.map(|c| c.min(1.0))
}

impl OverlapSession for Listen {
    fn frame_seconds(&self) -> f32 {
        STEP as f32 / SPEECH_RATE as f32
    }
    fn activity(&mut self, samples: &[f32]) -> Result<Vec<[f32; OVERLAP_SPEAKERS]>> {
        let mut out = Vec::with_capacity(samples.len().div_ceil(STEP));
        for window in samples.chunks(WINDOW) {
            self.window(window, &mut out)?;
        }
        Ok(out)
    }
}
