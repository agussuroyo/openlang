//! Owns the running session and tells the windows what it is doing.

mod provider_info;
mod settings_store;
mod speakers;
mod start_download;

use std::{
    cell::Cell,
    sync::{
        Arc, Mutex, TryLockError, Weak,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

use openlang_core::{
    Error, Result,
    auto_language::needs_detector,
    domain::{EventBody, SessionEvent, Speakers},
    ports::{
        EventSink, Halt, HaltFlag, Job, Options, Progress, Provider, Readiness, SecretStore,
        SpeechToText,
    },
    registry::{Registry, check_consent},
    session::{self, Plan, Session},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::{
    history, hotkey,
    lock::lock,
    settings::{Settings, SettingsFile, secret_key},
    windows::{self, Floating, SessionWindows},
};
pub use provider_info::ProviderInfo;
use settings_store::SettingsStore;
use speakers::{Missing, SpeakerDownload};
use start_download::{Ended, Paused, StartDownload};

pub type Shared = Arc<Engine>;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Idle,
    Starting,
    Preparing {
        name: String,
        progress: f32,
        /// True when Pause and Cancel can stop this download.
        can_halt: bool,
    },
    /// A download at Start was paused; Start goes on with it.
    Paused {
        name: String,
        progress: f32,
    },
    Listening,
    Stopping,
    Error {
        error: Error,
    },
}

/// A model that downloads while captions go on, for the island. Sent as `null` once it is done,
/// and with `error` when it failed: captions go on without it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Download {
    pub name: String,
    pub progress: f32,
    pub error: Option<Error>,
    pub paused: bool,
}

/// A download people can pause, resume or cancel from the island.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadTarget {
    /// The models a Start waits for.
    Start,
    Speakers,
}

/// What only the holder of the session lock may touch.
#[derive(Default)]
struct Running {
    session: Option<Session>,
    /// The history file of the conversation; a reopen keeps it.
    history_file: Option<u64>,
}

pub struct Engine {
    registry: Registry,
    secrets: Box<dyn SecretStore>,
    settings: Arc<SettingsStore>,
    status: Mutex<Status>,
    /// Held while starting or stopping, so the two never overlap.
    running: Mutex<Running>,
    /// Stops, and the download a Start waits for.
    start_download: StartDownload,
    /// Set while a reopen for changed settings waits for the session lock.
    reopen_asked: AtomicBool,
    /// The language of the last final transcript of the running session.
    heard: Arc<Mutex<Option<String>>>,
    history: history::Store,
    app: AppHandle,
    speakers: SpeakerDownload,
    /// For threads that outlive a call, such as the speaker model download.
    this: Weak<Engine>,
}

/// Keeps the language of each final transcript.
struct HeardLanguage(Arc<Mutex<Option<String>>>);

impl EventSink for HeardLanguage {
    fn accept(&self, event: &SessionEvent) -> Result<()> {
        if let EventBody::Transcript(t) = &event.body
            && t.segment.is_final
            && t.language != "und"
        {
            *lock(&self.0) = Some(t.language.clone());
        }
        Ok(())
    }
}

impl Engine {
    pub fn new(
        app: AppHandle,
        registry: Registry,
        file: SettingsFile,
        secrets: Box<dyn SecretStore>,
        history: history::Store,
    ) -> Shared {
        let settings = Arc::new(SettingsStore::load(file, &registry));
        Arc::new_cyclic(|this| Self {
            registry,
            secrets,
            settings,
            status: Mutex::new(Status::Idle),
            running: Mutex::default(),
            start_download: StartDownload::default(),
            reopen_asked: AtomicBool::new(false),
            heard: Arc::default(),
            history,
            app,
            speakers: SpeakerDownload::default(),
            this: this.clone(),
        })
    }

    pub fn settings(&self) -> Settings {
        self.settings.get()
    }

    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    fn set_status(&self, status: Status) {
        *lock(&self.status) = status.clone();
        let _ = self.app.emit("status", status);
    }

    /// A Start begins a new conversation, with its own history file. A reopen keeps the file.
    pub fn start(&self) -> Result<()> {
        let stops = self.start_download.stops();
        let mut running = lock(&self.running);
        if running.session.is_some() {
            return Ok(());
        }
        running.history_file = None;
        self.start_locked(&mut running, stops)
    }

    /// Opens a session unless a Stop came after `stops`; one asked meanwhile stops it again.
    /// A paused or cancelled download is not a failure: the status says so.
    fn start_locked(&self, running: &mut Running, stops: u64) -> Result<()> {
        let Some(halt) = self.start_download.begin(stops) else {
            self.set_status(Status::Idle);
            return Ok(());
        };
        self.set_status(Status::Starting);
        let opened = self.open(&halt, &mut running.history_file);
        let ended = self.start_download.end(stops);
        let error = match (opened, ended) {
            (Ok(session), ended) => {
                running.session = Some(session);
                if ended == Ended::Stopped {
                    self.stop_locked(running);
                } else {
                    self.set_status(Status::Listening);
                }
                return Ok(());
            }
            (Err(_), Ended::Cancelled) => return self.discard_paused_start(running),
            (Err(_), Ended::Paused { name, progress }) => {
                self.set_status(Status::Paused { name, progress });
                return Ok(());
            }
            (Err(Error::Paused(_) | Error::Cancelled(_)), _) => {
                self.set_status(Status::Idle);
                return Ok(());
            }
            (Err(error), _) => error,
        };
        self.set_status(Status::Error {
            error: error.clone(),
        });
        Err(error)
    }

    fn open(&self, halt: &HaltFlag, history_file: &mut Option<u64>) -> Result<Session> {
        let settings = self.settings();
        let mut plan = settings.plan(&self.registry, self.secrets.as_ref())?;
        self.prepare_models(&plan, halt)?;
        let tells_apart = self.tells_voices_apart(&plan);
        if !tells_apart {
            self.forget_failed_download();
        }
        // Never waited for: captions start unlabelled, and the session reopens once they are here.
        if self
            .speakers
            .wait_for(tells_apart, || self.fetch_missing_speakers(plan.speakers))
        {
            plan.speakers = Speakers::Off;
        }
        let mut sinks: Vec<Arc<dyn EventSink>> = vec![
            Arc::new(SessionWindows(self.app.clone())),
            Arc::new(HeardLanguage(self.heard.clone())),
        ];
        let file = *history_file.get_or_insert_with(history::now_ms);
        let settings = self.settings.clone();
        sinks.push(Arc::new(history::writer(
            &self.app,
            self.history.clone(),
            file,
            move || settings.read(|s| s.history.save),
        )));
        Session::start(&self.registry, &plan, sinks, &[])
    }

    /// Downloads what the preferred providers of `plan` still miss.
    fn prepare_models(&self, plan: &Plan, halt: &HaltFlag) -> Result<()> {
        let job = |options: &Options| job(&plan.source_language, &plan.target_language, options);
        // Only the preferred providers are prepared; fallbacks must already be usable.
        if let Some(c) = plan.stt.first() {
            let p = self.registry.stt(&c.id)?;
            check_consent(p.as_ref(), &c.options, plan.allow_network)?;
            let job = job(&c.options);
            self.prepare(self.stt_to_prepare(p, &job), &job, halt)?;
        }
        if let Some(c) = plan.translators.first() {
            let p = self.registry.translator(&c.id)?;
            check_consent(p.as_ref(), &c.options, plan.allow_network)?;
            self.prepare(p.clone(), &job(&c.options), halt)?;
        }
        // Every recognizer hears through it; under a megabyte. Without it captions still run on
        // loudness, and the voice stage reports why.
        if let Some(voice) = &self.registry.voice
            && let Err(error @ (Error::Paused(_) | Error::Cancelled(_))) =
                self.prepare(voice.clone(), &Job::default(), halt)
        {
            return Err(error);
        }
        Ok(())
    }

    /// What must be ready before `stt` runs `job`: the language detector when `stt` cannot find
    /// the language itself.
    fn stt_to_prepare(&self, stt: &Arc<dyn SpeechToText>, job: &Job) -> Arc<dyn Provider> {
        match &self.registry.detector {
            Some(detector) if needs_detector(stt.as_ref(), job) => detector.clone(),
            _ => stt.clone(),
        }
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn set_secret(&self, provider: &str, key: &str, value: &str) -> Result<()> {
        self.secrets.set(&secret_key(provider, key), value)
    }

    /// A download that pauses is kept with its job, so Cancel later throws away this one.
    fn prepare(&self, provider: Arc<dyn Provider>, job: &Job, halt: &HaltFlag) -> Result<()> {
        let readiness = provider.readiness(job);
        if !matches!(readiness, Readiness::NeedsDownload { .. }) {
            return readiness.into_result();
        }
        let name = provider.descriptor().name.to_owned();
        let can_halt = provider.can_halt();
        let reached = Cell::new(0.0);
        let report = |progress| {
            reached.set(progress);
            self.set_status(Status::Preparing {
                name: name.clone(),
                progress,
                can_halt,
            });
        };
        let prepared = provider.prepare(job, &Progress::new(&report, halt));
        if let Err(Error::Paused(_)) = prepared {
            self.start_download.pause(Paused {
                provider: provider.clone(),
                job: job.clone(),
                name: name.clone(),
                progress: reached.get(),
            });
        }
        prepared?;
        self.set_status(Status::Starting);
        provider.readiness(job).into_result()
    }

    fn tells_voices_apart(&self, plan: &Plan) -> bool {
        plan.sources
            .iter()
            .filter_map(|id| self.registry.source(id).ok())
            .any(|source| session::tells_apart(&self.registry, plan, source.origin()))
    }

    /// Starts, or shows the paused, download of the speaker models of `level` while one is missing.
    /// True until they are all here.
    fn fetch_missing_speakers(&self, level: Speakers) -> bool {
        let missing = self
            .registry
            .speaker_models(level)
            .into_iter()
            .any(|model| needs_download(model, &Job::default()));
        if !missing {
            self.forget_failed_download();
            return false;
        }
        match self.speakers.when_missing(level) {
            Missing::Fetch => self.spawn_speaker_download(level),
            Missing::Fetching => {}
            Missing::Paused(progress) => {
                self.show_download(Some(Download::speakers(progress, None, true)));
            }
        }
        true
    }

    /// A failed speaker download shown earlier no longer matters.
    fn forget_failed_download(&self) {
        if !self.speakers.is_fetching() {
            self.show_download(None);
        }
    }

    /// Runs the download `SpeakerDownload` just allowed on its own thread.
    fn spawn_speaker_download(&self, level: Speakers) {
        let Some(engine) = self.this.upgrade() else {
            return;
        };
        std::thread::spawn(move || engine.download_speakers(level));
    }

    /// Pause stops a download and keeps what it got; Cancel throws that away.
    pub fn halt_download(&self, target: DownloadTarget, halt: Halt) -> Result<()> {
        match target {
            DownloadTarget::Start => self.halt_start_download(halt),
            DownloadTarget::Speakers => {
                self.halt_speakers_download(halt);
                Ok(())
            }
        }
    }

    fn halt_start_download(&self, halt: Halt) -> Result<()> {
        if !self.start_download.halt(halt) {
            return Ok(());
        }
        // Held so no Start runs meanwhile; a Resume may have started one before it was had.
        self.discard_paused_start(&mut lock(&self.running))
    }

    /// Throws away the part of the download that paused, if it is still kept.
    fn discard_paused_start(&self, _held: &mut Running) -> Result<()> {
        let Some(paused) = self.start_download.take_paused() else {
            return Ok(());
        };
        if !needs_download(paused.provider.as_ref(), &paused.job) {
            self.set_status(Status::Idle);
            return Ok(());
        }
        let cancel = HaltFlag::default();
        cancel.ask(Halt::Cancel);
        let discarded = paused
            .provider
            .prepare(&paused.job, &Progress::new(&|_| {}, &cancel));
        self.set_status(Status::Idle);
        match discarded {
            Ok(()) | Err(Error::Cancelled(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn halt_speakers_download(&self, halt: Halt) {
        if let Some(level) = self.speakers.halt(halt) {
            self.spawn_speaker_download(level);
        }
    }

    /// Goes on with a paused download.
    pub fn resume_download(&self, target: DownloadTarget) -> Result<()> {
        if target == DownloadTarget::Start {
            return self.start();
        }
        self.speakers.resume();
        self.fetch_missing_speakers(self.settings().speakers);
        Ok(())
    }

    /// Tells the island how far a background download is; `None` once it is over.
    fn show_download(&self, download: Option<Download>) {
        let _ = self
            .app
            .emit_to(Floating::Island.label(), "download", download);
    }

    /// Reopens the running session with its speakers, when it went without them and the
    /// settings still want the models that are now here. The history goes on in the same file.
    /// A level changed during the download fetches its own models first.
    fn join_speakers(&self) -> Result<()> {
        let level = self.settings().speakers;
        if level == Speakers::Off || !self.speakers.is_waiting() {
            return Ok(());
        }
        if self.fetch_missing_speakers(level) {
            return Ok(());
        }
        self.reopen()
    }

    /// Stops and starts a running session under one lock, so it is built again from the settings
    /// and models, and goes on saving into the same history file. A Stop asked for meanwhile wins.
    fn reopen(&self) -> Result<()> {
        let stops = self.start_download.stops();
        let mut running = lock(&self.running);
        // From here on the settings it reads are the newest, so a later change asks again.
        self.reopen_asked.store(false, SeqCst);
        if running.session.is_none() {
            return Ok(());
        }
        self.stop_locked(&mut running);
        let started = self.start_locked(&mut running, stops);
        drop(running);
        self.remember_heard_language();
        started
    }

    /// Reopens on its own thread, so a settings change never waits for a Start's download.
    /// Changes made while one reopen waits are all taken by it.
    fn reopen_later(&self) {
        if self.reopen_asked.swap(true, SeqCst) {
            return;
        }
        let Some(engine) = self.this.upgrade() else {
            return;
        };
        // A failed start is already visible as a status.
        std::thread::spawn(move || engine.reopen());
    }

    pub fn stop(&self) {
        // A Start waiting for a download holds the lock until the download pauses.
        self.start_download.stop();
        self.stop_locked(&mut lock(&self.running));
        self.remember_heard_language();
    }

    fn stop_locked(&self, running: &mut Running) {
        if let Some(s) = running.session.take() {
            self.set_status(Status::Stopping);
            s.stop();
        }
        self.set_status(Status::Idle);
    }

    /// Next time Auto starts in it. Outside the session lock, which `update` takes.
    fn remember_heard_language(&self) {
        let Some(language) = lock(&self.heard).take() else {
            return;
        };
        // Not saving only costs the head start next time.
        let _ = self.update(|s| s.heard_language = Some(language));
    }

    pub fn toggle(&self) {
        // Starting can wait on a permission dialog; presses made meanwhile must not pile up.
        // A Start or reopen under way hears such a press as Stop.
        let running = match self.running.try_lock() {
            Ok(r) => r.session.is_some(),
            Err(TryLockError::Poisoned(e)) => e.into_inner().session.is_some(),
            Err(TryLockError::WouldBlock) => {
                self.start_download.stop();
                return;
            }
        };
        if running {
            self.stop();
        } else {
            // The failure is already visible as a status.
            let _ = self.start();
        }
    }

    /// Downloads the speaker models, then reopens a running session so its speaker stage joins.
    fn download_speakers(&self, level: Speakers) {
        let models = self.registry.speaker_models(level);
        let shown = Cell::new(0.0);
        let shown_percent = Cell::new(None);
        // One percent for all models, sent only when it moves.
        let show = |progress: f32| {
            shown.set(progress);
            let percent = (progress * 100.0) as u32;
            if shown_percent.replace(Some(percent)) == Some(percent) {
                return;
            }
            self.show_download(Some(Download::speakers(progress, None, false)));
        };
        let progress = Progress::new(&show, self.speakers.halt_flag());
        let share = 1.0 / models.len().max(1) as f32;
        let fetched = models.iter().enumerate().try_for_each(|(done, model)| {
            progress.part(done as f32 * share, share, |part| fetch(*model, part))
        });
        self.speakers.finished(&fetched, shown.get());
        match fetched {
            Ok(()) => {
                self.show_download(None);
                // A failed start is already visible as a status.
                let _ = self.join_speakers();
            }
            Err(Error::Paused(_)) => {
                self.show_download(Some(Download::speakers(shown.get(), None, true)));
            }
            Err(Error::Cancelled(_)) => self.show_download(None),
            Err(error) => self.show_download(Some(Download::speakers(0.0, Some(error), false))),
        }
    }

    /// Changes the settings from their current value. Never call it on the main thread: replacing the
    /// shortcut may need that thread while another change waits here.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        debug_assert_ne!(std::thread::current().name(), Some("main"));
        let (changes, new) = {
            let writing = self.settings.write();
            let old = writing.current();
            let mut new = old.clone();
            change(&mut new);
            // Checked before `fit`, which would quietly put the default in its place.
            hotkey::parse(&new.hotkey)?;
            let new = new.fit(&self.registry);
            if new == old {
                return Ok(());
            }
            let changes = old.changes(&new);
            if changes.hotkey {
                hotkey::replace(&self.app, Some(&old.hotkey), &new.hotkey)?;
            }
            if let Err(e) = writing.save(&new) {
                // The shortcut in use must stay the one the settings name.
                if changes.hotkey
                    && let Err(back) = hotkey::replace(&self.app, Some(&new.hotkey), &old.hotkey)
                {
                    return Err(Error::Config(format!("{e}; {back}")));
                }
                return Err(e);
            }
            let _ = self.app.emit("settings", &new);
            (changes, new)
        };
        // Outside the lock, placing windows may wait for the main thread; it reads the newest settings.
        windows::arrange(&self.app, &self.settings());
        // Each call adds or removes a native view, so only when the switch moved.
        if changes.backdrop {
            windows::backdrop(&self.app, new.subtitle.backdrop);
        }
        if changes.pipeline {
            self.reopen_later();
        }
        Ok(())
    }
}

/// What a provider is asked to work with: from `source` (`None` detects) into `target`.
fn job(source: &Option<String>, target: &str, options: &Options) -> Job {
    Job {
        source: source.clone(),
        target: target.to_owned(),
        options: options.clone(),
    }
}

fn needs_download(model: &dyn Provider, job: &Job) -> bool {
    matches!(model.readiness(job), Readiness::NeedsDownload { .. })
}

fn fetch(model: &dyn Provider, progress: &Progress) -> Result<()> {
    let job = Job::default();
    if needs_download(model, &job) {
        model.prepare(&job, progress)?;
    }
    model.readiness(&job).into_result()
}
