//! 3D-Speaker CAM++ (Apache-2.0), trained on Chinese and English: a 192 number vector per
//! voice, from Kaldi filter banks with each bin's mean taken away.

use std::path::Path;

use openlang_core::{Result, domain::SPEECH_RATE, ports::*};
use tract_onnx::prelude::*;

use crate::{
    fbank::{BINS, Fbank},
    module::{File, Kind, Module, Plan, failed, load, numbers},
};

pub struct Embedder;

impl Kind for Embedder {
    const ID: &'static str = "campplus";
    const NAME: &'static str = "Voice prints";
    const SUMMARY: &'static str = "Tells one voice from another, on this computer.";
    const FILES: &'static [File] = &[File {
        name: "3dspeaker-campplus-zh-en-advanced.onnx",
        url: "https://huggingface.co/csukuangfj/speaker-embedding-models/resolve/a8055d6daef723a6a4ecf4de233708575bf4994f/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        bytes: 28_281_165,
        sha256: "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b",
    }];
    type Loaded = TypedRunnableModel;

    fn load(directory: &Path) -> Result<Plan> {
        let plan = load(&Self::FILES[0].path(directory), &[])?;
        Embed::new(plan.clone()).embed(&[0.0; SPEECH_RATE])?;
        Ok(plan)
    }
}

impl SpeakerEmbedder for Module<Embedder> {
    fn open(&self) -> Result<Box<dyn SpeakerSession>> {
        Ok(Box::new(Embed::new(self.loaded()?)))
    }
}

struct Embed {
    plan: Plan,
    fbank: Fbank,
    features: Vec<f32>,
}

impl Embed {
    fn new(plan: Plan) -> Self {
        Self {
            plan,
            fbank: Fbank::new(),
            features: Vec::new(),
        }
    }
}

/// Takes each bin's mean over all frames away, so the room and microphone count less.
fn remove_means(features: &mut [f32]) {
    let frames = (features.len() / BINS).max(1) as f32;
    for bin in 0..BINS {
        let mean = features.iter().skip(bin).step_by(BINS).sum::<f32>() / frames;
        features
            .iter_mut()
            .skip(bin)
            .step_by(BINS)
            .for_each(|v| *v -= mean);
    }
}

impl SpeakerSession for Embed {
    /// The vector has length 1, so the dot product of two is how alike they are.
    fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        self.fbank.compute(samples, &mut self.features);
        let frames = self.features.len() / BINS;
        if frames == 0 {
            return Err(failed("a voice print needs at least 25 ms of audio"));
        }
        remove_means(&mut self.features);
        let input = Tensor::from_shape(&[1, frames, BINS], &self.features).map_err(failed)?;
        let outputs = self.plan.run(tvec!(input.into())).map_err(failed)?;
        let mut vector = numbers(&outputs, 0)?.to_vec();
        let length = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
        vector
            .iter_mut()
            .for_each(|v| *v /= length.max(f32::EPSILON));
        Ok(vector)
    }
}
