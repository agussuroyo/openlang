use std::path::{Path, PathBuf};

use openlang_core::{
    Error, Result, cpu,
    ports::{Progress, Readiness, unsupported},
};
use openlang_models::{Bundle, Download};

pub struct Model {
    pub id: &'static str,
    pub label: &'static str,
    pub bytes: u64,
    sha256: &'static str,
    /// Hugging Face repository holding `<id>.bin`.
    repository: &'static str,
}

const WHISPER: &str = "ggerganov/whisper.cpp";

pub const ALL: &[Model] = &[
    Model {
        id: "ggml-base-q5_1",
        label: "Base, 60 MB (fast)",
        bytes: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        repository: WHISPER,
    },
    Model {
        id: "ggml-small-q5_1",
        label: "Small, 190 MB (more accurate)",
        bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        repository: WHISPER,
    },
    Model {
        id: "ggml-large-v3-turbo-q5_0",
        label: "Large v3 turbo, 574 MB (most accurate, heaviest)",
        bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        repository: WHISPER,
    },
];

/// The default model, also the language detector's.
pub const BASE: &Model = &ALL[0];

/// Silero VAD, converted for whisper.cpp. Hears voices through music and effects.
pub const SILERO: Model = Model {
    id: "ggml-silero-v6.2.0",
    label: "Voice detection",
    bytes: 885_098,
    sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
    repository: "ggml-org/whisper-vad",
};

pub fn find(id: &str) -> Result<&'static Model> {
    ALL.iter()
        .find(|m| m.id == id)
        .ok_or_else(|| Error::Config(format!("model `{id}`")))
}

impl Model {
    pub fn path(&self, directory: &Path) -> PathBuf {
        directory.join(format!("{}.bin", self.id))
    }

    fn bundle(&self, directory: &Path) -> Bundle<'static> {
        let download = Download {
            url: format!(
                "https://huggingface.co/{}/resolve/main/{}.bin",
                self.repository, self.id
            ),
            bytes: self.bytes,
            sha256: self.sha256,
            gzip: false,
        };
        [(download, self.path(directory))].into_iter().collect()
    }

    pub fn readiness(&self, directory: &Path) -> Readiness {
        if let Err(e) = cpu::check(cpu::Baseline::Ggml) {
            return unsupported(e.to_string());
        }
        self.bundle(directory).readiness()
    }

    pub fn download(&self, directory: &Path, progress: &Progress) -> Result<()> {
        self.bundle(directory).fetch(progress)
    }
}
