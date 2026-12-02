//! Two macOS voices, four turns and one 3 s overlap, heard as fast as possible.
#![cfg(target_os = "macos")]

use std::{ops::Range, sync::OnceLock, time::Instant};

use openlang_contract::{make_ready, speak};
use openlang_core::{ports::Job, registry::Registry};

const RATE: usize = openlang_core::domain::SPEECH_RATE;
const GAP: usize = RATE * 3 / 10;
const OVERLAP: usize = 3 * RATE;

/// Each voice alone, on the same timeline as the mix.
#[cfg_attr(not(separates), allow(dead_code))]
struct Talk {
    samantha: Vec<f32>,
    daniel: Vec<f32>,
    mix: Vec<f32>,
    /// Where each voice talks alone, by turn, and where both talk.
    turns: Vec<(&'static str, Range<usize>)>,
    both: Range<usize>,
}

fn place(track: &mut Vec<f32>, at: usize, voice: &[f32]) -> Range<usize> {
    track.resize(track.len().max(at + voice.len()), 0.0);
    track[at..at + voice.len()].copy_from_slice(voice);
    at..at + voice.len()
}

fn talk() -> Talk {
    let lines = [
        (
            "Samantha",
            "The weather is lovely today, so we should walk to the park.",
        ),
        (
            "Daniel",
            "I would rather stay inside and finish reading my book first.",
        ),
        (
            "Samantha",
            "Come on, the sun is out and the flowers are all in bloom right now, it is the best time of year.",
        ),
        (
            "Daniel",
            "Fine, but only if we stop for coffee on the way back home, and you carry the heavy bags all the way up the hill.",
        ),
    ];
    let (mut samantha, mut daniel) = (Vec::new(), Vec::new());
    let mut ranges = Vec::new();
    let mut end = 0;
    for (turn, (voice, text)) in lines.into_iter().enumerate() {
        let audio = speak(voice, text);
        let at = if turn == 3 { end - OVERLAP } else { end + GAP };
        let track = if voice == "Samantha" {
            &mut samantha
        } else {
            &mut daniel
        };
        let range = place(track, at, &audio);
        end = range.end;
        ranges.push((voice, range));
    }
    let length = samantha.len().max(daniel.len());
    samantha.resize(length, 0.0);
    daniel.resize(length, 0.0);
    let mix = samantha.iter().zip(&daniel).map(|(s, d)| s + d).collect();
    let both = ranges[3].1.start..ranges[2].1.end;
    let mut turns = ranges;
    turns[2].1.end = both.start;
    turns[3].1.start = both.end;
    Talk {
        samantha,
        daniel,
        mix,
        turns,
        both,
    }
}

struct Fixture {
    registry: Registry,
    talk: Talk,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let mut registry = Registry::default();
        let models = std::env::temp_dir().join("openlang-test-models");
        openlang_audio_speakers::register(&mut registry, models);
        let job = Job::default();
        make_ready(registry.overlap.as_deref().unwrap(), &job);
        make_ready(registry.embedder.as_deref().unwrap(), &job);
        if let Some(separator) = registry.separator.as_deref() {
            make_ready(separator, &job);
        }
        Fixture {
            registry,
            talk: talk(),
        }
    })
}

fn seconds(samples: usize) -> f64 {
    openlang_core::domain::speech_duration(samples).as_secs_f64()
}

fn report(what: &str, started: Instant, audio: usize) {
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{what}: {millis:.0} ms, {:.1} ms per 1 s of audio",
        millis / seconds(audio)
    );
}

#[test]
#[ignore = "real models: make test-models"]
fn voice_prints_tell_voices_apart() {
    let f = fixture();
    let started = Instant::now();
    let mut session = f.registry.embedder.as_ref().unwrap().open().unwrap();
    report("voice prints open", started, RATE);
    let started = Instant::now();
    let prints: Vec<(&str, Vec<f32>)> = f
        .talk
        .turns
        .iter()
        .map(|(voice, r)| (*voice, session.embed(&f.talk.mix[r.clone()]).unwrap()))
        .collect();
    let heard: usize = f.talk.turns.iter().map(|(_, r)| r.len()).sum();
    report("voice prints", started, heard);
    for (i, (a, x)) in prints.iter().enumerate() {
        for (b, y) in &prints[i + 1..] {
            let alike: f32 = x.iter().zip(y).map(|(x, y)| x * y).sum();
            println!("{a} and {b}: {alike:.2}");
            if a == b {
                assert!(alike > 0.55, "{a} twice: {alike}");
            } else {
                assert!(alike < 0.55, "{a} and {b}: {alike}");
            }
        }
    }
}

#[test]
#[ignore = "real models: make test-models"]
fn overlap_is_heard() {
    let f = fixture();
    let mut session = f.registry.overlap.as_ref().unwrap().open().unwrap();
    let started = Instant::now();
    let frames = session.activity(&f.talk.mix).unwrap();
    report("overlap", started, f.talk.mix.len());
    let step = session.frame_seconds() as f64;
    let share_of_two = |r: &Range<usize>| {
        let first = (seconds(r.start) / step) as usize;
        let last = ((seconds(r.end) / step) as usize).min(frames.len());
        let two = frames[first..last]
            .iter()
            .filter(|f| f.iter().filter(|&&c| c > 0.5).count() >= 2)
            .count();
        two as f32 / (last - first) as f32
    };
    let during = share_of_two(&f.talk.both);
    println!("two voices heard in {:.0} % of the overlap", during * 100.0);
    assert!(during > 0.6, "{during}");
    // Frames near the overlap may still hear its start or end.
    let edge = RATE / 4;
    for (voice, r) in &f.talk.turns {
        let alone = share_of_two(&(r.start + edge..r.end - edge));
        println!("{voice} alone, two voices heard in {:.0} %", alone * 100.0);
        assert!(alone < 0.1, "{voice}: {alone}");
    }
}

/// Intel Macs have no separator: `separates` comes from this crate's build.rs.
#[cfg(separates)]
mod separation {
    use super::*;
    use openlang_core::ports::SeparatorSession;

    /// Scale-invariant signal to distortion ratio in dB.
    fn si_sdr(estimate: &[f32], reference: &[f32]) -> f32 {
        let dot: f32 = estimate.iter().zip(reference).map(|(e, r)| e * r).sum();
        let power: f32 = reference.iter().map(|r| r * r).sum();
        let scale = dot / power;
        let target: f32 = reference.iter().map(|r| (scale * r).powi(2)).sum();
        let noise: f32 = estimate
            .iter()
            .zip(reference)
            .map(|(e, r)| (e - scale * r).powi(2))
            .sum();
        10.0 * (target / noise).log10()
    }

    fn lift(f: &Fixture, enrollment: Range<usize>, source: &[f32], name: &str) {
        let separator = f.registry.separator.clone().unwrap();
        let started = Instant::now();
        let mut session = separator.open(&source[enrollment]).unwrap();
        report(&format!("{name} learnt"), started, RATE);
        // A fork lifts the same voice at the same time, as kept audio is lifted beside live.
        let mut fork = session.fork().unwrap();
        let started = Instant::now();
        let lift_all = |session: &mut Box<dyn SeparatorSession>| {
            let mut out = Vec::with_capacity(f.talk.mix.len());
            for chunk in f.talk.mix.chunks(512) {
                session.extract(chunk, &mut out).unwrap();
            }
            out
        };
        let (out, forked) = std::thread::scope(|scope| {
            let forked = scope.spawn(|| lift_all(&mut fork));
            (lift_all(&mut session), forked.join().unwrap())
        });
        report(
            &format!("{name} lifted twice at once"),
            started,
            f.talk.mix.len(),
        );
        assert!(out == forked, "{name}: a fork lifts differently");
        let late = session.delay();
        let both = f.talk.both.clone();
        let before = si_sdr(&f.talk.mix[both.clone()], &source[both.clone()]);
        let after = si_sdr(&out[both.start + late..both.end + late], &source[both]);
        println!("{name} in the overlap: mix {before:.1} dB, lifted {after:.1} dB");
        assert!(after - before >= 10.0, "{name}: {before} to {after}");
    }

    #[test]
    #[ignore = "real models: make test-models"]
    fn separation_lifts_each_voice() {
        let f = fixture();
        let first = |voice| {
            f.talk
                .turns
                .iter()
                .find(|(v, _)| *v == voice)
                .unwrap()
                .1
                .clone()
        };
        lift(f, first("Samantha"), &f.talk.samantha, "Samantha");
        lift(f, first("Daniel"), &f.talk.daniel, "Daniel");
    }
}
