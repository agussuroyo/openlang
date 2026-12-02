//! Real recognition and translation of spoken audio.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("skipped: Apple speech and translation exist on macOS only");
}

#[cfg(target_os = "macos")]
fn main() {
    // No test harness here, so the ignored tier is chosen by hand, as `#[ignore]` would.
    if !std::env::args().any(|a| a == "--ignored" || a == "--include-ignored") {
        println!("skipped: real models, run by make test-models");
        return;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRunLoopRun();
    }
    std::thread::spawn(|| {
        let ok = std::panic::catch_unwind(run).is_ok();
        std::process::exit(if ok { 0 } else { 1 });
    });
    unsafe { CFRunLoopRun() };
}

#[cfg(target_os = "macos")]
fn run() {
    use openlang_contract as contract;
    use openlang_core::{auto_language::Detection, ports::*, registry::Registry};
    use std::sync::Arc;

    let mut registry = Registry::default();
    openlang_provider_apple::register(&mut registry);
    let stt = registry.stt("apple-speech").unwrap().as_ref();
    let translator = registry.translator("apple-translate").unwrap().as_ref();
    for (voice, source, target, text, expect) in [
        (
            "Samantha",
            "en-US",
            "id",
            "Good morning everyone. Today we will review the project budget.",
            "anggaran",
        ),
        (
            "Eddy (Japanese (Japan))",
            // Primary tags, as the language detector gives them.
            "ja",
            "id",
            "今日は会議があります。よろしくお願いします。",
            "rapat",
        ),
        (
            "Damayanti",
            "id",
            "en",
            "Selamat pagi. Hari ini kita membahas anggaran proyek.",
            "budget",
        ),
    ] {
        let job = Job {
            source: Some(source.into()),
            target: target.into(),
            options: Options::new(),
        };
        contract::stops_without_audio(stt, &job);
        // In real time, as words show while someone talks.
        let speech = contract::speak(voice, text);
        let heard = contract::speech(stt, &job, &speech, contract::Pace::RealTime);
        assert!(heard.partials > 0, "no partial results");
        let translated = contract::translation(translator, &job, &heard.text);
        assert!(
            translated.to_lowercase().contains(expect),
            "missing `{expect}`"
        );
    }
    let job = Job {
        source: Some("en-US".into()),
        target: "id".into(),
        options: Options::new(),
    };
    let text = "Listeners, imagine a friend asks, would you rather have a picnic in the park or watch a \
         movie at home this Saturday? Choose one now, even if you could go either way. In a \
         moment, you will pause us and give yourself one minute to answer out loud, explaining \
         your choice, your reasons, and what you would do there. [[slnc 900]] Last weekend we had \
         Saturday afternoon free, so we talked about it over breakfast, and in the end we chose \
         the park, because the weather was perfect and we had not been outside all week.";
    let talk = contract::Talk::default().turn(&contract::speak("Samantha", text), text, 0, 0.0);
    // Auto language needs a detector, and voices are found by another; the app takes both from
    // Whisper.
    let mut whisper = Registry::default();
    openlang_provider_whisper::register(&mut whisper, contract::models());
    let auto = |hint: Option<&str>| {
        whisper.detector.clone().map(|detector| Detection {
            detector,
            hint: hint.map(str::to_owned),
        })
    };
    // No time limits measured for Apple yet, so the talk is heard as fast as Apple takes it and
    // each case only has to caption it. Auto without a hint keeps at most 10 s of audio until it
    // knows the language, which only audio coming in real time never outgrows.
    let (fast, real_time) = (contract::Pace::Fast, contract::Pace::RealTime);
    for (detection, pace) in [
        (None, fast),
        (auto(None), real_time),
        (auto(Some("en")), fast),
    ] {
        let engines = contract::Engines {
            stt: registry.stt("apple-speech").unwrap().clone(),
            translator: registry.translator("apple-translate").unwrap().clone(),
            detection,
            voice: whisper.voice.clone(),
            enhancer: None,
        };
        let finals = contract::transcribe(&engines, &job, &talk.samples, pace);
        let recall = contract::recall(&talk, &finals);
        // 0.98 measured in each case on an M1 Pro: one word of 48 missed.
        assert!(
            recall.iter().all(|&heard| heard >= 0.9),
            "{recall:?} {finals:?}"
        );
    }
    let bad = Job {
        source: Some("tlh".into()),
        ..Job::default()
    };
    assert!(matches!(stt.readiness(&bad), Readiness::Unsupported { .. }));
    assert!(stt.open(&Job::default(), Arc::new(|_| {})).is_err());
}
