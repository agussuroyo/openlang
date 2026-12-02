//! Real recognition. Downloads the 60 MB base model once. Speech comes from macOS `say`, so the
//! tests that need it run on macOS only.

use openlang_contract as contract;
use openlang_core::{ports::*, registry::Registry};

fn registry() -> Registry {
    let mut registry = Registry::default();
    openlang_provider_whisper::register(&mut registry, contract::models());
    registry
}

#[test]
#[ignore = "real models: make test-models"]
fn stops_without_audio() {
    let registry = registry();
    contract::stops_without_audio(registry.stt("whisper").unwrap().as_ref(), &Job::default());
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "real models: make test-models"]
fn recognizes_speech_and_detects_the_language() {
    let registry = registry();
    let stt = registry.stt("whisper").unwrap().as_ref();
    for (voice, text, expect, language) in [
        (
            "Samantha",
            "Good morning everyone. Today we will review the project budget.",
            "budget",
            "en",
        ),
        (
            "Damayanti",
            "Selamat pagi. Hari ini kita membahas anggaran proyek.",
            "anggaran",
            "id",
        ),
    ] {
        let speech = contract::speak(voice, text);
        let heard = contract::speech(stt, &Job::default(), &speech, contract::Pace::Fast);
        println!("{}", heard.text);
        assert!(heard.text.to_lowercase().contains(expect), "{}", heard.text);
        assert_eq!(heard.language.as_deref(), Some(language));
    }
}

/// ggml aborts at process exit while a Whisper session still holds GPU memory, so a session
/// dropped while it decodes, without `finish`, lets go of it as it is dropped. A failure aborts
/// this test binary once its tests are done.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "real models: make test-models"]
fn a_session_dropped_while_decoding_lets_go_of_the_gpu() {
    use std::{sync::Arc, time::Duration};

    use openlang_core::domain::{AudioChunk, AudioFormat};

    let registry = registry();
    let stt = registry.stt("whisper").unwrap();
    contract::make_ready(stt.as_ref(), &Job::default());
    let speech = contract::speak(
        "Samantha",
        "Good morning everyone. Today we review the budget.",
    );
    let mut session = stt.open(&Job::default(), Arc::new(|_| {})).unwrap();
    for part in speech.chunks(800) {
        let chunk = AudioChunk {
            format: AudioFormat::SPEECH,
            samples: part.to_vec(),
            at: Duration::ZERO,
            speech: None,
        };
        session.push(&chunk).unwrap();
    }
    drop(session);
}

#[test]
#[ignore = "real models: make test-models"]
fn voices_are_told_from_music() {
    let voice = registry().voice.unwrap();
    let speech = contract::sample_speech();
    // Without speech, only the music was checked.
    let Some(heard) = contract::voice(voice.as_ref(), speech.as_deref()) else {
        return;
    };
    assert!(heard > 0.9, "heard {heard:.2} of the voice");
}

fn detector() -> Box<dyn DetectorSession> {
    let detector = registry().detector.unwrap();
    contract::make_ready(detector.as_ref(), &Job::default());
    detector
        .open(["en", "id", "ja"].map(String::from).to_vec())
        .unwrap()
}

#[test]
#[ignore = "real models: make test-models"]
fn detector_ignores_silence() {
    assert_eq!(detector().detect(&vec![0.0; 48_000]).unwrap(), None);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "real models: make test-models"]
fn detector_names_the_language() {
    let mut session = detector();
    for (voice, text, language) in [
        (
            "Samantha",
            "Good morning everyone. Today we review the budget.",
            "en",
        ),
        (
            "Damayanti",
            "Selamat pagi. Hari ini kita membahas anggaran proyek.",
            "id",
        ),
        (
            "Eddy (Japanese (Japan))",
            "今日は会議があります。よろしくお願いします。",
            "ja",
        ),
    ] {
        let speech = contract::speak(voice, text);
        let started = std::time::Instant::now();
        let found = session.detect(&speech).unwrap().unwrap();
        println!("{language}: {found:?} in {:?}", started.elapsed());
        assert_eq!(found.language, language);
    }
}
