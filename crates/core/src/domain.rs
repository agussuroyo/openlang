use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Bump when a serialized event changes shape, so stored history stays readable.
pub const EVENT_SCHEMA: u32 = 8;

macro_rules! id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[cfg_attr(feature = "ts", derive(ts_rs::TS))]
        pub struct $name(pub Uuid);

        impl $name {
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }
    };
}
id!(SessionId);
id!(SegmentId);

/// Which side of the conversation the audio came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    System,
    Microphone,
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::System => "system audio",
            Self::Microphone => "the microphone",
        })
    }
}

/// Who said a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Speaker {
    /// The microphone's user.
    You,
    /// A voice told apart in this session, numbered from 1 in the order first heard.
    Person { number: u8 },
}

/// How much work goes into telling voices apart; each level loads only the models it needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Speakers {
    Off,
    Labels,
    /// Labels, and two voices at once are lifted apart before they are recognized.
    #[default]
    Separate,
}

impl Speaker {
    /// Who is known from the audio source alone.
    pub fn of(origin: Origin) -> Option<Self> {
        (origin == Origin::Microphone).then_some(Self::You)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFormat {
    pub const SPEECH: Self = Self {
        sample_rate: 16_000,
        channels: 1,
    };

    /// How long `samples`, interleaved over all channels, last.
    pub fn duration(&self, samples: usize) -> Duration {
        Duration::from_secs_f64(
            samples as f64 / f64::from(self.channels) / f64::from(self.sample_rate),
        )
    }
}

pub const SPEECH_RATE: usize = AudioFormat::SPEECH.sample_rate as usize;

pub fn speech_duration(samples: usize) -> Duration {
    AudioFormat::SPEECH.duration(samples)
}

/// Samples of `AudioFormat::SPEECH` in `duration`, rounded down.
pub const fn speech_samples(duration: Duration) -> usize {
    let samples = duration.as_nanos() * SPEECH_RATE as u128 / 1_000_000_000;
    if samples > usize::MAX as u128 {
        usize::MAX
    } else {
        samples as usize
    }
}

/// Interleaved PCM.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    pub format: AudioFormat,
    pub samples: Vec<f32>,
    /// Where the chunk begins, from the start of the session. The pump stamps it on the
    /// session's one clock: when the audio arrived, less its length. Every stage that changes the
    /// samples (the resampler, `EnhanceNode`, `VoiceNode`) counts on from the first chunk it got,
    /// so after them it is that arrival plus the audio heard since. It falls behind real time when
    /// samples are lost, the source reopens or the clocks drift, which `SeparateNode` allows for.
    pub at: Duration,
    /// Chance this chunk is speech, from 0 to 1. The voice stage sends one `voice::FRAME` per
    /// chunk with it set; before that stage it is `None`.
    pub speech: Option<f32>,
}

impl AudioChunk {
    /// Where this chunk's last sample ends, from the start of the session.
    pub fn end(&self) -> Duration {
        self.at + self.format.duration(self.samples.len())
    }

    /// Exact digital silence: every sample is zero, as a muted or idle source sends.
    pub fn is_silence(&self) -> bool {
        self.samples.iter().all(|s| *s == 0.0)
    }
}

/// Identity and timing shared by everything derived from one stretch of speech.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Segment {
    pub id: SegmentId,
    pub revision: u32,
    pub origin: Origin,
    /// `None` while not known, or when speakers are not told apart.
    pub speaker: Option<Speaker>,
    #[cfg_attr(feature = "ts", ts(type = "{ secs: number; nanos: number }"))]
    pub start: Duration,
    #[cfg_attr(feature = "ts", ts(type = "{ secs: number; nanos: number }"))]
    pub end: Duration,
    pub is_final: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Transcript {
    pub segment: Segment,
    /// `None` while Auto was asked for and the recognizer did not say which it heard.
    pub language: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Translation {
    pub segment: Segment,
    pub source: String,
    pub language: String,
    pub text: String,
    /// How much of `text` will not change before the final, in UTF-16 code units (as JavaScript
    /// counts): the translations of the leading clauses, and pieces of a growing clause, whose
    /// words settled (`settle.rs`). All of it in a final.
    pub settled: usize,
}

/// One voice talking, and what finds it in a mix of voices.
#[derive(Debug, Clone, PartialEq)]
pub struct Talker {
    pub speaker: Speaker,
    /// 16 kHz mono of this voice alone, up to 3 s: what a separator learns it from.
    pub enrollment: Arc<Vec<f32>>,
}

/// Who talks in a stretch of a lane's audio, the one who talked first first; empty while nobody
/// known does. It follows the audio it tells about, and replaces what came before about the
/// same time.
#[derive(Debug, Clone, PartialEq)]
pub struct Talkers {
    pub from: Duration,
    pub to: Duration,
    pub talkers: Vec<Talker>,
}

/// Who talked becomes known only after some of their speech: each `Talkers` tells again about
/// this long before its end, so who said a final may be told up to this long after it ended.
pub(crate) const SPEAKER_LATE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub enum Packet {
    Audio(Arc<AudioChunk>),
    Talkers(Arc<Talkers>),
    Transcript(Arc<Transcript>),
    Translation(Arc<Translation>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    Audio,
    Talkers,
    Transcript,
    Translation,
}

impl Packet {
    pub fn kind(&self) -> PacketKind {
        match self {
            Self::Audio(_) => PacketKind::Audio,
            Self::Talkers(_) => PacketKind::Talkers,
            Self::Transcript(_) => PacketKind::Transcript,
            Self::Translation(_) => PacketKind::Translation,
        }
    }

    pub fn segment(&self) -> Option<&Segment> {
        match self {
            Self::Audio(_) | Self::Talkers(_) => None,
            Self::Transcript(p) => Some(&p.segment),
            Self::Translation(p) => Some(&p.segment),
        }
    }

    /// True when a newer revision of the same segment makes this one worthless.
    pub fn is_partial(&self) -> bool {
        self.segment().is_some_and(|s| !s.is_final)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SessionEvent {
    pub schema: u32,
    pub session: SessionId,
    pub body: EventBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EventBody {
    Started(SessionInfo),
    Transcript(Transcript),
    Translation(Translation),
    /// No sample above digital zero for a while. Normal when nothing is playing.
    Silent {
        origin: Origin,
        silent: bool,
    },
    /// How loud the source is right now, 0 (quiet) to 1, sent while there is sound.
    Level {
        origin: Origin,
        level: f32,
    },
    Overrun {
        origin: Origin,
        lost_samples: u64,
    },
    Failed {
        node: String,
        error: crate::Error,
    },
    /// A model `node` reported missing (`Failed` with `ModelMissing`) is there now, such as a
    /// translation model that downloaded for a newly heard language.
    Arrived {
        node: String,
    },
    /// Sent after every final segment has been delivered.
    Ended {
        ended_at_unix_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SessionInfo {
    pub started_at_unix_ms: u64,
    pub origins: Vec<Origin>,
    pub source_language: Option<String>,
    pub target_language: String,
    pub stt: Vec<String>,
    pub translators: Vec<String>,
    /// Sources whose voices are told apart, so their lines may still get a speaker.
    pub told_apart: Vec<Origin>,
}
