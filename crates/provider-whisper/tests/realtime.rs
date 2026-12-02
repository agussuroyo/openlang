//! The free pipeline on every platform: Whisper, then Bergamot. Captions must keep up with
//! speech, also while every core is busy, over music, at any volume and with many people
//! talking.
#![cfg(target_os = "macos")]

use openlang_contract::{self as contract, Engines, Talk};
use openlang_core::{
    auto_language::Detection,
    domain::{SPEECH_RATE, speech_duration},
    ports::*,
    registry::Registry,
};
use openlang_speech_chunks::PRE_ROLL;

const MONOLOGUE: &str = "Listeners, imagine a friend asks, would you rather have a picnic in the \
     park or watch a movie at home this Saturday? Choose one now, even if you could go either \
     way. [[slnc 900]] Last weekend we had Saturday afternoon free, so we talked about it over \
     breakfast, and in the end we chose the park, because the weather was perfect.";

/// About 20 s told without a pause, as a narrator in a film: no pause ends a sentence.
const NARRATION: &str = "The old lighthouse stood at the edge of the cliff for more than a \
     hundred years and every night its keeper climbed the stairs to light the lamp. Ships far out \
     at sea watched for the beam and knew the rocks were near. One winter a storm broke the \
     great window and the keeper carried a lantern up the stairs himself so the light would \
     never go out.";

/// Who says what, how long after the one before (negative: over their last words), and how
/// loud against the others.
const CONVERSATION: &[(&str, &str, i64, f32)] = &[
    (
        "Samantha",
        "Did you finish the report for the meeting tomorrow morning?",
        0,
        0.0,
    ),
    (
        "Daniel",
        "Almost, I still need the numbers from the sales team.",
        250,
        -12.0,
    ),
    (
        "Karen",
        "I sent them yesterday afternoon, check your email again.",
        300,
        0.0,
    ),
    (
        "Fred",
        "Wait, which email address did you use for that?",
        200,
        0.0,
    ),
    (
        "Moira",
        "The one on the shared calendar, I think it was the old one.",
        -400,
        0.0,
    ),
    (
        "Samantha",
        "Then let us print everything and decide after lunch.",
        350,
        0.0,
    ),
];

/// Two languages in one talk, as in a meeting between countries.
const BILINGUAL: &[(&str, &str)] = &[
    (
        "Samantha",
        "Good morning everyone, thank you for joining the call today.",
    ),
    (
        "Damayanti",
        "Selamat pagi, terima kasih sudah mengundang kami ke rapat ini.",
    ),
    (
        "Samantha",
        "Let us start with the plan for the next three months.",
    ),
];

fn bilingual() -> Talk {
    BILINGUAL
        .iter()
        .fold(Talk::default(), |talk, (voice, text)| {
            talk.turn(&contract::speak(voice, text), text, 400, 0.0)
        })
}

fn narration() -> Talk {
    Talk::default().turn(&contract::speak("Samantha", NARRATION), NARRATION, 0, 0.0)
}

fn monologue() -> Talk {
    Talk::default().turn(&contract::speak("Samantha", MONOLOGUE), MONOLOGUE, 0, 0.0)
}

/// With `levels`, each person speaks at their own level; without, all equally loud.
fn conversation(levels: bool) -> Talk {
    CONVERSATION
        .iter()
        .fold(Talk::default(), |talk, (voice, text, gap, db)| {
            let db = if levels { *db } else { 0.0 };
            talk.turn(&contract::speak(voice, text), text, *gap, db)
        })
}

/// One talk and what a viewer must get from it.
struct Case<'a> {
    name: &'static str,
    engines: &'a Engines,
    talk: Talk,
    stress: bool,
    /// Milliseconds from the start of each sentence, which includes `PRE_ROLL` of sound before
    /// speech, to its first text and translation.
    first_text: u64,
    /// The share of each turn's words that must be heard.
    recall: Vec<f32>,
}

impl<'a> Case<'a> {
    fn new(name: &'static str, engines: &'a Engines, talk: Talk) -> Self {
        let turns = talk.turns.len();
        Self {
            name,
            engines,
            talk,
            stress: false,
            // One second after the voice began.
            first_text: 1000 + speech_duration(PRE_ROLL).as_millis() as u64,
            recall: vec![0.9; turns],
        }
    }

    /// Under music Whisper base writes nothing until it has heard more of a sentence: up to
    /// 1.9 s with music as loud as the voice (measured).
    fn over_music(name: &'static str, engines: &'a Engines, talk: Talk) -> Self {
        Self {
            first_text: 2600,
            ..Self::new(name, engines, talk)
        }
    }

    /// What this case missed, after printing what it measured.
    fn check(self, job: &Job) -> Vec<String> {
        let Self { name, .. } = self;
        let report = contract::latency(self.engines, job, &self.talk, self.stress);
        println!("{name}: {report:#?}");
        let mut missed = Vec::new();
        let mut want = |ok: bool, what: String| {
            if !ok {
                missed.push(format!("{name}: {what}"));
            }
        };
        let gap = report
            .translation
            .median
            .saturating_sub(report.transcript.median);
        want(
            gap < contract::budget(600),
            format!("translation adds {gap:?}"),
        );
        want(
            report.partial_lag.median < contract::budget(600),
            format!("partials lag {:?}", report.partial_lag.median),
        );
        for first in [&report.first_original, &report.first_text] {
            want(
                first.max < contract::budget(self.first_text),
                format!("a sentence's first words took {:?}", first.max),
            );
        }
        // Captions hide after 6 s without news; while anyone talks they must keep coming.
        want(
            report.longest_wait < contract::budget(2000),
            format!("nothing new for {:?}", report.longest_wait),
        );
        want(
            report.translation.max < contract::budget(2000),
            format!(
                "a sentence waited {:?} after its end",
                report.translation.max
            ),
        );
        // Dimmed words turn solid soon. Measured on an M1 Pro, idle and with another job loading
        // every core: original medians up to 1.0 s, the longest 6.1 s in a conversation over
        // music, where a word waits for its final. A translated word settles only with its whole
        // clause, so it never changes: medians up to 2.8 s, the longest 7.4 s in a 25-word
        // sentence told without a comma.
        for (line, unsettled, median, max) in [
            ("original", &report.unsettled_original, 1300, 7000),
            ("translation", &report.unsettled_translation, 3700, 9500),
        ] {
            want(
                unsettled.median < contract::budget(median)
                    && unsettled.max < contract::budget(max),
                format!("{line} words stayed dimmed {unsettled:?}"),
            );
        }
        // A solid word is a promise: the translation never rewrites it while the words it
        // translates stay. Whisper rewriting words it agreed on (`changed_original`) is the
        // recognizer's doing, and changes their translation too (`changed_translation_rewritten`).
        want(
            report.changed_translation.is_empty(),
            format!(
                "solid translated words changed: {:#?}",
                report.changed_translation
            ),
        );
        for (turn, (heard, needed)) in report.recall.iter().zip(&self.recall).enumerate() {
            want(
                heard >= needed,
                format!("turn {turn} heard {heard:.2} of its words"),
            );
        }
        missed
    }
}

#[test]
#[ignore = "real time: make test-realtime"]
fn realtime_captions_keep_up_with_speech() {
    // CI runners are virtual machines without a usable GPU; Whisper there runs about seven times
    // slower than on a real Mac, so they cannot say whether captions keep up.
    if std::env::var_os("CI").is_some() {
        println!("skipped on CI: needs a real machine");
        return;
    }
    let models = contract::models();
    let mut registry = Registry::default();
    openlang_provider_whisper::register(&mut registry, models.clone());
    openlang_provider_bergamot::register(&mut registry, models);
    openlang_audio_dialogue::register(&mut registry);
    let job = Job {
        source: Some("en-US".into()),
        target: "id".into(),
        options: Options::new(),
    };
    let engines = Engines {
        stt: registry.stt("whisper").unwrap().clone(),
        translator: registry.translator("bergamot").unwrap().clone(),
        detection: None,
        voice: registry.voice.clone(),
        enhancer: registry.enhancer.clone(),
    };
    // Whisper detects the language itself, so Auto needs no hint.
    let auto = Engines {
        detection: registry.detector.clone().map(|detector| Detection {
            detector,
            hint: None,
        }),
        ..engines.clone()
    };
    // One word in a short turn may go. Moira starts over Fred's last words: two voices at once
    // are written as one, so those two turns may lose two.
    let conversation_recall = vec![0.85, 0.85, 0.85, 0.75, 0.75, 0.85];
    // Every case runs before any fails, so one run shows all of them.
    let mut missed = [
        Case::new("en", &engines, monologue()),
        Case::new("narration without pauses", &engines, narration()),
        Case {
            stress: true,
            ..Case::new("en, busy", &engines, monologue())
        },
        Case::new("auto", &auto, monologue()),
        Case::over_music("music 12 dB under", &engines, monologue().with_music(-12.0)),
        Case {
            recall: vec![0.8],
            ..Case::over_music("music as loud", &auto, monologue().with_music(0.0))
        },
        Case::new("quiet playback", &engines, monologue().louder(-20.0)),
        Case {
            recall: conversation_recall.clone(),
            ..Case::new("conversation", &auto, conversation(true))
        },
        Case {
            recall: vec![0.85; BILINGUAL.len()],
            ..Case::new("two languages", &auto, bilingual())
        },
        Case {
            recall: conversation_recall.clone(),
            ..Case::over_music(
                "conversation over music",
                &auto,
                conversation(false).with_music(-6.0),
            )
        },
        // Daniel, 12 dB under the others, sits about 6 dB under the music: dialogue extraction
        // lifts him out of it.
        Case {
            recall: conversation_recall.clone(),
            ..Case::over_music(
                "soft voice under louder music",
                &auto,
                conversation(true).with_music(-6.0),
            )
        },
    ]
    .into_iter()
    .flat_map(|case| case.check(&job))
    .collect::<Vec<_>>();
    // Music alone is nobody talking.
    let music = contract::soundtrack(SPEECH_RATE * 12);
    let heard = contract::transcribe(&engines, &job, &music, contract::Pace::RealTime);
    if !heard.is_empty() {
        missed.push(format!("music became {heard:?}"));
    }
    assert!(missed.is_empty(), "{missed:#?}");
}
