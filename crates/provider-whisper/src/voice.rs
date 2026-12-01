//! Silero voice detection, run by whisper.cpp on the CPU. Tells voices from music and effects
//! for every recognizer.

use std::{collections::VecDeque, path::PathBuf};

use openlang_core::{Error, Result, cpu, ports::*, voice::FRAME};
use whisper_rs::{WhisperVadContext, WhisperVadContextParams};

use crate::{failed, models::SILERO};

/// whisper.cpp resets the model's memory on every call, so each call hears the second before the
/// frames it answers. Less misses voices over loud music (97 % found at this length, measured).
const CONTEXT: usize = 32;
/// Frames answered per call: 128 ms. Each call costs about 2 ms of one core.
const HOP: usize = 4;

pub struct Silero {
    descriptor: Descriptor,
    models: PathBuf,
}

impl Silero {
    pub fn new(models: PathBuf) -> Self {
        Self {
            descriptor: Descriptor {
                id: "silero",
                name: "Voice detection",
                summary: "Tells voices from music and effects, on this computer.",
                fields: vec![],
            },
            models,
        }
    }
}

impl Provider for Silero {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }
    fn location(&self, _: &Options) -> Location {
        Location::OnDevice
    }
    fn languages(&self) -> Languages {
        Languages {
            tags: vec![],
            can_detect: false,
        }
    }
    fn readiness(&self, _: &Job) -> Readiness {
        SILERO.readiness(&self.models)
    }
    fn prepare(&self, _: &Job, progress: &Progress) -> Result<()> {
        SILERO.download(&self.models, progress)
    }
    fn can_halt(&self) -> bool {
        true
    }
}

impl VoiceDetector for Silero {
    fn open(&self) -> Result<Box<dyn VoiceSession>> {
        self.readiness(&Job::default()).into_result()?;
        cpu::check(cpu::Baseline::Ggml)?;
        let path = SILERO.path(&self.models);
        let path = path
            .to_str()
            .ok_or_else(|| Error::Provider(format!("voice model path {}", path.display())))?;
        let mut params = WhisperVadContextParams::new();
        params.set_n_threads(1);
        params.set_use_gpu(false);
        Ok(Box::new(Listen {
            vad: WhisperVadContext::new(path, params).map_err(failed)?,
            heard: VecDeque::new(),
            waiting: 0,
        }))
    }
}

struct Listen {
    vad: WhisperVadContext,
    /// The context and the frames not answered yet.
    heard: VecDeque<f32>,
    waiting: usize,
}

impl Listen {
    fn answer(&mut self) -> Result<Vec<f32>> {
        if self.waiting == 0 {
            return Ok(Vec::new());
        }
        let samples = self.heard.make_contiguous();
        self.vad.detect_speech(samples).map_err(failed)?;
        let chances = self.vad.probabilities();
        if chances.len() * FRAME != samples.len() {
            return Err(Error::Provider(format!(
                "voice detection answered {} windows for {} samples",
                chances.len(),
                samples.len()
            )));
        }
        let answers = chances[chances.len() - self.waiting..].to_vec();
        let excess = self.heard.len().saturating_sub(CONTEXT * FRAME);
        self.heard.drain(..excess);
        self.waiting = 0;
        Ok(answers)
    }
}

impl VoiceSession for Listen {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        self.heard.extend(samples);
        self.waiting += samples.len() / FRAME;
        if self.waiting < HOP {
            return Ok(Vec::new());
        }
        self.answer()
    }
    fn flush(&mut self) -> Result<Vec<f32>> {
        self.answer()
    }
    /// Silence not heard is still the context of the frames after it.
    fn silence(&mut self, frames: usize) {
        self.heard.extend(std::iter::repeat_n(0.0, frames * FRAME));
        let excess = self.heard.len().saturating_sub(CONTEXT * FRAME);
        self.heard.drain(..excess);
    }
}
