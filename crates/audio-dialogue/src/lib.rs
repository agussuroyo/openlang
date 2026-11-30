//! DeepFilterNet3, run on the CPU by `deep-filter-rt`, lifts voices out of music and effects
//! before speech is looked for. The model is built in, so nothing is downloaded.

use std::sync::Arc;

use deep_filter_rt::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::Array2;
use openlang_core::{Error, Result, domain::AudioFormat, ports::*, registry::Registry};

pub fn register(registry: &mut Registry) {
    registry.enhancer = Some(Arc::new(Dialogue {
        descriptor: Descriptor {
            id: "dialogue",
            name: "Dialogue",
            summary: "Lifts voices out of music and effects, on this computer.",
            fields: vec![],
        },
    }));
}

/// How far music and effects are lowered. Deeper also takes from the voices: a voice 6 dB under
/// the music was heard 90 % at 18 dB and 60 % without a limit (measured).
const LIMIT_DB: f32 = 18.0;

const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 1,
};

struct Dialogue {
    descriptor: Descriptor,
}

impl Provider for Dialogue {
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
        Readiness::Ready
    }
    fn prepare(&self, _: &Job, _: &dyn Fn(f32)) -> Result<()> {
        Ok(())
    }
}

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Provider(format!("dialogue: {e}"))
}

impl Enhancer for Dialogue {
    fn format(&self) -> AudioFormat {
        FORMAT
    }
    fn open(&self) -> Result<Box<dyn EnhanceSession>> {
        let params = RuntimeParams::default_with_ch(1).with_atten_lim(LIMIT_DB);
        let model = DfTract::new(DfParams::default(), &params).map_err(failed)?;
        let hop = model.hop_size;
        Ok(Box::new(Lift {
            skip: model.delay(),
            model,
            noisy: Array2::zeros((1, hop)),
            clean: Array2::zeros((1, hop)),
            waiting: Vec::new(),
            given: 0,
            returned: 0,
        }))
    }
}

struct Lift {
    model: DfTract,
    noisy: Array2<f32>,
    clean: Array2<f32>,
    /// Less than one hop, waiting for the rest.
    waiting: Vec<f32>,
    /// Output samples still to drop: the model answers this late.
    skip: usize,
    given: usize,
    returned: usize,
}

impl Lift {
    fn hop(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.noisy
            .row_mut(0)
            .assign(&ndarray::ArrayView1::from(samples));
        self.model
            .process(self.noisy.view(), self.clean.view_mut())
            .map_err(failed)?;
        let row = self.clean.row(0);
        let drop = self.skip.min(row.len());
        self.skip -= drop;
        out.extend(row.iter().skip(drop));
        Ok(())
    }
}

impl EnhanceSession for Lift {
    fn process(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        self.given += samples.len();
        self.waiting.extend_from_slice(samples);
        let hop = self.model.hop_size;
        let whole = self.waiting.len() / hop * hop;
        let frames: Vec<f32> = self.waiting.drain(..whole).collect();
        let mut out = Vec::with_capacity(whole);
        for frame in frames.chunks(hop) {
            self.hop(frame, &mut out)?;
        }
        self.returned += out.len();
        Ok(out)
    }

    /// Silence pushes out what the model still holds.
    fn flush(&mut self) -> Result<Vec<f32>> {
        let hop = self.model.hop_size;
        let mut out = Vec::new();
        let mut rest = std::mem::take(&mut self.waiting);
        while self.returned + out.len() < self.given {
            rest.resize(hop, 0.0);
            self.hop(&rest, &mut out)?;
            rest.clear();
        }
        out.truncate(self.given - self.returned);
        self.returned = self.given;
        Ok(out)
    }
}
