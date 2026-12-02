use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    Error, Result,
    auto_language::{self, Detection},
    domain::*,
    graph::{Graph, GraphBuilder, NodeId, Port, Reporter},
    nodes::*,
    ports::*,
    registry::{Registry, SpeakerStage, check_consent},
};

#[derive(Debug, Clone)]
pub struct Choice {
    pub id: String,
    pub options: Options,
}

/// How often partials are translated, unless a plan asks otherwise.
pub const PARTIAL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct Plan {
    pub sources: Vec<String>,
    /// In order of preference.
    pub stt: Vec<Choice>,
    pub translators: Vec<Choice>,
    pub source_language: Option<String>,
    /// With Auto, the language heard last time: recognition starts in it at once.
    pub language_hint: Option<String>,
    pub target_language: String,
    pub allow_network: bool,
    pub partial_interval: Duration,
    pub speakers: Speakers,
}

/// When a session needs a provider ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Start waits for it.
    Required,
    /// Start prepares it, but the session runs without it, such as the voice detector:
    /// loudness then decides.
    Optional,
    /// The session starts without it, and runs with it once it is ready: the speaker models.
    Later,
}

/// A provider that must be ready for a plan, with the job it will run.
pub struct Needed {
    pub provider: Arc<dyn Provider>,
    pub job: Job,
    pub need: Need,
}

impl Plan {
    /// The job of a provider with `options` in this plan.
    pub fn job(&self, options: &Options) -> Job {
        Job {
            source: self.source_language.clone(),
            target: self.target_language.clone(),
            options: options.clone(),
        }
    }

    /// Everything that must be ready for this plan, after consent is checked. Only the preferred
    /// recognizer and translator: fallbacks must already be usable. Speaker models only when a
    /// source's voices are told apart.
    pub fn needs(&self, registry: &Registry) -> Result<Vec<Needed>> {
        let mut needs = Vec::new();
        for (stt, job) in self.resolve(preferred(&self.stt), |id| registry.stt(id))? {
            needs.push(Needed {
                provider: auto_language::to_prepare(&stt, registry.detector.as_ref(), &job),
                job,
                need: Need::Required,
            });
        }
        for (translator, job) in
            self.resolve(preferred(&self.translators), |id| registry.translator(id))?
        {
            needs.push(Needed {
                provider: translator,
                job,
                need: Need::Required,
            });
        }
        if let Some(voice) = &registry.voice {
            needs.push(Needed {
                provider: voice.clone(),
                job: Job::default(),
                need: Need::Optional,
            });
        }
        if self.tells_voices_apart(registry) {
            for model in registry.speaker_models(self.speakers) {
                needs.push(Needed {
                    provider: model,
                    job: Job::default(),
                    need: Need::Later,
                });
            }
        }
        Ok(needs)
    }

    /// The providers `find` gives for `choices`, in order, each with its job, once the user
    /// allowed each to run.
    fn resolve<'a, T: Provider + ?Sized + 'a>(
        &self,
        choices: &[Choice],
        find: impl Fn(&str) -> Result<&'a Arc<T>>,
    ) -> Result<Vec<(Arc<T>, Job)>> {
        choices
            .iter()
            .map(|c| {
                let provider = find(&c.id)?.clone();
                check_consent(provider.as_ref(), &c.options, self.allow_network)?;
                Ok((provider, self.job(&c.options)))
            })
            .collect()
    }

    /// True when the voices of any source are told apart.
    fn tells_voices_apart(&self, registry: &Registry) -> bool {
        self.sources
            .iter()
            .filter_map(|id| registry.source(id).ok())
            .any(|source| tells_apart(registry, self, source.origin()))
    }
}

/// The first of `choices`, if any.
fn preferred(choices: &[Choice]) -> &[Choice] {
    &choices[..choices.len().min(1)]
}

/// Where an extension can connect. Transcript and translation are lane A's only: lane B, the
/// second voice in an overlap, is not tapped yet.
pub struct Taps {
    pub session: SessionId,
    pub origin: Origin,
    pub audio: NodeId,
    pub transcript: NodeId,
    pub translation: NodeId,
}

/// Adds branches, such as spoken output or note taking, without touching the live pipeline.
pub trait Extension: Send + Sync {
    fn attach(&self, graph: &mut GraphBuilder, taps: &Taps) -> Result<()>;
}

/// The graph of one source and the thread that feeds it.
struct Pipeline {
    graph: Graph,
    pump: JoinHandle<()>,
}

/// What every speech lane of a session shares.
struct Speech {
    stt: Vec<(Arc<dyn SpeechToText>, Job)>,
    translators: Vec<(Arc<dyn Translator>, Job)>,
    detection: Option<Detection>,
    target_language: String,
    partial_interval: Duration,
}

impl Speech {
    /// Wires recognition, translation and the sinks of `lane` after `from`. Returns the
    /// transcript and translation nodes.
    fn lane(
        &self,
        b: &mut GraphBuilder,
        from: Port,
        lane: Lane,
        origin: Origin,
        sinks: &[Arc<dyn EventSink>],
        session: SessionId,
    ) -> Result<(NodeId, NodeId)> {
        let stt = SttNode::new(self.stt.clone(), self.detection.clone(), origin, lane);
        let translate = TranslateNode::new(
            self.translators.clone(),
            self.target_language.clone(),
            self.partial_interval,
            lane,
        );
        let transcript = b.add_from(Box::new(stt), &[from])?;
        let translation = b.add(Box::new(translate), &[transcript])?;
        for sink in sinks {
            b.add(
                Box::new(SinkNode::new(sink.clone(), session)),
                &[transcript, translation],
            )?;
        }
        Ok((transcript, translation))
    }
}

/// True when the voices of `origin` are told apart in a session of `plan`.
fn tells_apart(registry: &Registry, plan: &Plan, origin: Origin) -> bool {
    speaker_stage(registry, plan, origin).is_some()
}

/// How the voices of `origin` are told apart, if at all. The only place that reads
/// `Plan::speakers`.
fn speaker_stage<'a>(
    registry: &'a Registry,
    plan: &Plan,
    origin: Origin,
) -> Option<SpeakerStage<'a>> {
    // The microphone's user is known without listening.
    if Speaker::of(origin).is_some() {
        return None;
    }
    registry.speaker_stage(plan.speakers)
}

/// Where lane A and, with a separator, lane B start after `voice`, from how voices are told
/// apart.
fn speech_lanes(
    b: &mut GraphBuilder,
    stage: Option<SpeakerStage>,
    voice: NodeId,
    detector: Option<Arc<dyn VoiceDetector>>,
) -> Result<(Port, Option<Port>)> {
    let Some(stage) = stage else {
        return Ok((voice.into(), None));
    };
    let speakers = b.add(
        Box::new(SpeakerNode::new(
            stage.overlap.clone(),
            stage.embedder.clone(),
        )),
        &[voice],
    )?;
    let Some(separator) = stage.separator else {
        return Ok((speakers.into(), None));
    };
    let separate = b.add(
        Box::new(SeparateNode::new(separator.clone(), detector)),
        &[speakers],
    )?;
    Ok((
        separate.output(Lane::A.output()),
        Some(separate.output(Lane::B.output())),
    ))
}

pub struct Session {
    pub id: SessionId,
    stop: Arc<AtomicBool>,
    pipelines: Vec<Pipeline>,
    sinks: Vec<Arc<dyn EventSink>>,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn broadcast(sinks: &[Arc<dyn EventSink>], session: SessionId, body: EventBody) {
    let event = SessionEvent {
        schema: EVENT_SCHEMA,
        session,
        body,
    };
    for s in sinks {
        // A sink that cannot store a status event must not stop the translation.
        let _ = s.accept(&event);
    }
}

impl Session {
    pub fn start(
        registry: &Registry,
        plan: &Plan,
        sinks: Vec<Arc<dyn EventSink>>,
        extensions: &[Arc<dyn Extension>],
    ) -> Result<Self> {
        if plan.sources.is_empty() {
            return Err(Error::Config("no audio source selected".into()));
        }
        let resampler = registry
            .resampler
            .clone()
            .ok_or_else(|| Error::Config("no resampler installed".into()))?;
        let stt = plan.resolve(&plan.stt, |id| registry.stt(id))?;
        let translators = plan.resolve(&plan.translators, |id| registry.translator(id))?;
        let sources = plan
            .sources
            .iter()
            .map(|s| registry.source(s).cloned())
            .collect::<Result<Vec<_>>>()?;

        let mut session = Self {
            id: SessionId::new(),
            stop: Arc::new(AtomicBool::new(false)),
            pipelines: Vec::new(),
            sinks,
        };
        broadcast(
            &session.sinks,
            session.id,
            EventBody::Started(SessionInfo {
                started_at_unix_ms: unix_ms(),
                origins: sources.iter().map(|s| s.origin()).collect(),
                source_language: plan.source_language.clone(),
                target_language: plan.target_language.clone(),
                stt: plan.stt.iter().map(|c| c.id.clone()).collect(),
                translators: plan.translators.iter().map(|c| c.id.clone()).collect(),
                told_apart: sources
                    .iter()
                    .map(|s| s.origin())
                    .filter(|&o| tells_apart(registry, plan, o))
                    .collect(),
            }),
        );
        let speech = Speech {
            stt,
            translators,
            detection: registry.detector.clone().map(|detector| Detection {
                detector,
                hint: plan.language_hint.clone(),
            }),
            target_language: plan.target_language.clone(),
            partial_interval: plan.partial_interval,
        };
        // One clock for all lanes keeps the conversation in order.
        let clock = Instant::now();
        for source in sources {
            let opened = session
                .build(
                    registry,
                    plan,
                    &speech,
                    &resampler,
                    extensions,
                    source.origin(),
                )
                .and_then(|b| session.open_pipeline(b, source, clock));
            match opened {
                Ok(pipeline) => session.pipelines.push(pipeline),
                Err(e) => {
                    session.stop();
                    return Err(e);
                }
            }
        }
        Ok(session)
    }

    /// The graph of one source, from its audio to the sinks and extensions.
    fn build(
        &self,
        registry: &Registry,
        plan: &Plan,
        speech: &Speech,
        resampler: &Arc<dyn TransformFactory>,
        extensions: &[Arc<dyn Extension>],
        origin: Origin,
    ) -> Result<GraphBuilder> {
        let mut b = GraphBuilder::default();
        let audio = match &registry.enhancer {
            Some(enhancer) => {
                let raw = b.root(Box::new(TransformNode::new(
                    resampler.create(enhancer.format()),
                )))?;
                let lifted = b.add(Box::new(EnhanceNode::new(enhancer.clone())), &[raw])?;
                b.add(
                    Box::new(TransformNode::new(resampler.create(AudioFormat::SPEECH))),
                    &[lifted],
                )?
            }
            None => b.root(Box::new(TransformNode::new(
                resampler.create(AudioFormat::SPEECH),
            )))?,
        };
        let voice = b.add(Box::new(VoiceNode::new(registry.voice.clone())), &[audio])?;
        let stage = speaker_stage(registry, plan, origin);
        let (a, second) = speech_lanes(&mut b, stage, voice, registry.voice.clone())?;
        let (transcript, translation) =
            speech.lane(&mut b, a, Lane::A, origin, &self.sinks, self.id)?;
        if let Some(from) = second {
            speech.lane(&mut b, from, Lane::B, origin, &self.sinks, self.id)?;
        }
        let taps = Taps {
            session: self.id,
            origin,
            audio,
            transcript,
            translation,
        };
        for e in extensions {
            e.attach(&mut b, &taps)?;
        }
        Ok(b)
    }

    fn open_pipeline(
        &self,
        builder: GraphBuilder,
        source: Arc<dyn AudioSource>,
        clock: Instant,
    ) -> Result<Pipeline> {
        let (sinks, id) = (self.sinks.clone(), self.id);
        let reporter: Reporter = Arc::new(move |node, error| {
            broadcast(
                &sinks,
                id,
                EventBody::Failed {
                    node: node.into(),
                    error,
                },
            );
        });
        let opened = source.open()?;
        let graph = builder.start(reporter)?;
        let pump = Pump {
            source,
            opened: Some(opened),
            stop: self.stop.clone(),
            sinks: self.sinks.clone(),
            session: id,
            clock,
            silent_for: Duration::ZERO,
            silent: false,
            level: 0.0,
            peak: 0.0,
            level_at: Instant::now(),
        };
        let input = graph.input();
        let pump = std::thread::spawn(move || pump.run(&input));
        Ok(Pipeline { graph, pump })
    }

    /// Waits for the last spoken words to be translated and delivered, but never longer than
    /// `STOP_LIMIT` in all.
    pub fn stop(mut self) {
        self.stop.store(true, SeqCst);
        let deadline = Instant::now() + STOP_LIMIT;
        for pipeline in std::mem::take(&mut self.pipelines) {
            // The pump hands over its last audio first. One stuck on a full queue is let go
            // when the graph is cancelled at the deadline.
            while !pipeline.pump.is_finished() && Instant::now() < deadline {
                std::thread::sleep(STOP_POLL);
            }
            for node in pipeline.graph.finish_by(deadline) {
                self.failed(&node, "did not finish in time; its last words are lost");
            }
            if pipeline.pump.join().is_err() {
                self.failed("source", "audio pump panicked");
            }
        }
        broadcast(
            &self.sinks,
            self.id,
            EventBody::Ended {
                ended_at_unix_ms: unix_ms(),
            },
        );
    }

    fn failed(&self, node: &str, why: &str) {
        let body = EventBody::Failed {
            node: node.into(),
            error: Error::Graph(why.into()),
        };
        broadcast(&self.sinks, self.id, body);
    }
}

const STOP_LIMIT: Duration = Duration::from_secs(6);
/// How often stopping looks whether a pump is done.
const STOP_POLL: Duration = Duration::from_millis(10);
const TICK: Duration = Duration::from_millis(20);
/// Sound bars move at this rate, whatever the tick.
const LEVEL_EVERY: Duration = Duration::from_millis(50);
const SILENCE_AFTER: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_secs(1);

struct Pump {
    source: Arc<dyn AudioSource>,
    opened: Option<(crate::realtime::AudioReader, Box<dyn Capture>)>,
    stop: Arc<AtomicBool>,
    sinks: Vec<Arc<dyn EventSink>>,
    session: SessionId,
    clock: Instant,
    silent_for: Duration,
    silent: bool,
    level: f32,
    /// Loudest chunk since the last `Level` event.
    peak: f32,
    level_at: Instant,
}

/// Room noise and quieter, in dBFS. It counts as quiet.
const NOISE_FLOOR: f32 = -50.0;
/// Loud speech or music, in dBFS. It fills the scale.
const LOUD: f32 = -10.0;

/// Loudness of a chunk from 0 to 1, from its RMS between `NOISE_FLOOR` and `LOUD`.
fn loudness(samples: &[f32]) -> f32 {
    let decibels = 20.0 * crate::voice::level(samples).max(1e-6).log10();
    ((decibels - NOISE_FLOOR) / (LOUD - NOISE_FLOOR)).clamp(0.0, 1.0)
}

impl Pump {
    fn send(&self, body: EventBody) {
        broadcast(&self.sinks, self.session, body);
    }

    fn run(mut self, input: &crate::graph::Emitter) {
        while !self.stop.load(SeqCst) {
            if self.opened.as_ref().is_some_and(|(r, _)| r.is_invalid()) {
                self.drain(input);
                self.opened = None;
            }
            if self.opened.is_none() {
                match self.source.open() {
                    Ok(o) => self.opened = Some(o),
                    Err(error) => {
                        self.send(EventBody::Failed {
                            node: "source".into(),
                            error,
                        });
                        self.sleep(RETRY);
                        continue;
                    }
                }
            }
            self.sleep(TICK);
            self.drain(input);
        }
        self.drain(input);
    }

    fn sleep(&self, d: Duration) {
        let until = Instant::now() + d;
        while !self.stop.load(SeqCst) && Instant::now() < until {
            std::thread::sleep(TICK.min(until.saturating_duration_since(Instant::now())));
        }
    }

    fn drain(&mut self, input: &crate::graph::Emitter) {
        let Some((reader, _)) = &mut self.opened else {
            return;
        };
        let samples = reader.read(usize::MAX);
        let (format, lost) = (reader.format, reader.take_lost());
        let origin = self.source.origin();
        if lost > 0 {
            self.send(EventBody::Overrun {
                origin,
                lost_samples: lost,
            });
        }
        if samples.is_empty() {
            return;
        }
        let length = format.duration(samples.len());
        let chunk = AudioChunk {
            format,
            samples,
            at: self.clock.elapsed().saturating_sub(length),
            segment: None,
            speech: None,
        };
        if chunk.is_silence() {
            self.silent_for += length;
        } else {
            self.silent_for = Duration::ZERO;
        }
        let silent = self.silent_for >= SILENCE_AFTER;
        if silent != self.silent {
            self.silent = silent;
            self.send(EventBody::Silent { origin, silent });
        }
        // Quiet after quiet sends nothing, so an idle session stays idle.
        self.peak = self.peak.max(loudness(&chunk.samples));
        if self.level_at.elapsed() >= LEVEL_EVERY {
            let level = std::mem::take(&mut self.peak);
            self.level_at = Instant::now();
            if level > 0.0 || self.level > 0.0 {
                self.level = level;
                self.send(EventBody::Level { origin, level });
            }
        }
        input.emit(Packet::Audio(Arc::new(chunk)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loudness_ignores_room_noise_and_fills_with_loud_sound() {
        assert_eq!(loudness(&[]), 0.0);
        assert_eq!(loudness(&[0.0; 160]), 0.0);
        assert_eq!(loudness(&[1.0, -1.0, 1.0, -1.0]), 1.0);
        assert_eq!(loudness(&[0.002, -0.002]), 0.0, "-54 dB room noise");
        let speech = loudness(&[0.1, -0.1, 0.1, -0.1]);
        assert!((speech - 0.75).abs() < 1e-3, "-20 dB speech: {speech}");
    }
}
