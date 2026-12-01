//! Owns the running session and tells the windows what it is doing.

mod settings_store;
mod speakers;

use std::{
    cell::Cell,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
};

use openlang_core::{
    Error, Result,
    auto_language::to_prepare,
    domain::{EventBody, SessionEvent, Speakers},
    ports::{
        Descriptor, EventSink, Halt, HaltFlag, Job, Options, Progress, Provider, Readiness,
        SecretStore,
    },
    registry::{Registry, check_consent},
    session::{self, Plan, Session},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::{
    history, hotkey,
    settings::{Settings, SettingsFile, secret_key},
    windows::{self, Floating, SessionWindows},
};
use settings_store::SettingsStore;
use speakers::{Missing, SpeakerDownload};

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

pub struct Engine {
    registry: Registry,
    secrets: Box<dyn SecretStore>,
    settings: Arc<SettingsStore>,
    status: Mutex<Status>,
    /// Held while starting or stopping, so the two never overlap.
    session: Mutex<Option<Session>>,
    /// Counts the Stops people asked for, so a reopen under way never starts again after one.
    stops_asked: AtomicU64,
    /// The language of the last final transcript of the running session.
    heard: Arc<Mutex<Option<String>>>,
    history: history::Store,
    app: AppHandle,
    /// Pauses or cancels the download a Start waits for.
    start_halt: HaltFlag,
    speakers: SpeakerDownload,
    history_file: Mutex<Option<u64>>,
    /// For threads that outlive a call, such as the speaker model download.
    this: Weak<Engine>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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
            session: Mutex::new(None),
            stops_asked: AtomicU64::new(0),
            heard: Arc::default(),
            history,
            app,
            start_halt: HaltFlag::default(),
            speakers: SpeakerDownload::default(),
            history_file: Mutex::new(None),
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
        let mut session = lock(&self.session);
        if session.is_some() {
            return Ok(());
        }
        *lock(&self.history_file) = None;
        self.start_locked(&mut session)
    }

    fn start_locked(&self, session: &mut Option<Session>) -> Result<()> {
        let stops = self.stops_asked.load(SeqCst);
        self.start_halt.clear();
        self.set_status(Status::Starting);
        let error = match self.open() {
            Ok(s) => {
                *session = Some(s);
                self.set_status(Status::Listening);
                return Ok(());
            }
            Err(error) => error,
        };
        let stopped = self.stops_asked.load(SeqCst) != stops;
        // A Cancel asked while the download was pausing still throws its part away.
        if matches!(error, Error::Paused(_)) && self.start_halt.get() == Some(Halt::Cancel) {
            return self.discard_paused_start();
        }
        match (&error, self.status()) {
            (Error::Paused(_), Status::Preparing { name, progress, .. }) if !stopped => {
                self.set_status(Status::Paused { name, progress });
            }
            (Error::Paused(_) | Error::Cancelled(_), _) => self.set_status(Status::Idle),
            _ => {
                self.set_status(Status::Error {
                    error: error.clone(),
                });
                return Err(error);
            }
        }
        // Not a failure: the status says the download waits or was thrown away.
        Ok(())
    }

    fn open(&self) -> Result<Session> {
        let settings = self.settings();
        let mut plan = settings.plan(&self.registry, self.secrets.as_ref())?;
        self.prepare_models(&plan)?;
        let tells_apart = self.tells_voices_apart(&plan);
        if !tells_apart {
            self.forget_failed_download();
        }
        // Never waited for: captions start unlabelled, and the session reopens once they are here.
        if self
            .speakers
            .wait_for(tells_apart, || self.speakers_missing(plan.speakers))
        {
            plan.speakers = Speakers::Off;
        }
        let mut sinks: Vec<Arc<dyn EventSink>> = vec![
            Arc::new(SessionWindows(self.app.clone())),
            Arc::new(HeardLanguage(self.heard.clone())),
        ];
        let file = self.history_file();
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
    fn prepare_models(&self, plan: &Plan) -> Result<()> {
        let job = |options: &Options| job(&plan.source_language, &plan.target_language, options);
        // Only the preferred providers are prepared; fallbacks must already be usable.
        if let Some(c) = plan.stt.first() {
            let p = self.registry.stt(&c.id)?;
            check_consent(p.as_ref(), &c.options, plan.allow_network)?;
            let job = job(&c.options);
            self.prepare(to_prepare(p.as_ref(), self.detector(), &job), &job)?;
        }
        if let Some(c) = plan.translators.first() {
            let p = self.registry.translator(&c.id)?;
            check_consent(p.as_ref(), &c.options, plan.allow_network)?;
            self.prepare(p.as_ref(), &job(&c.options))?;
        }
        // Every recognizer hears through it; under a megabyte. Without it captions still run on
        // loudness, and the voice stage reports why.
        if let Some(voice) = &self.registry.voice
            && let Err(error @ (Error::Paused(_) | Error::Cancelled(_))) =
                self.prepare(voice.as_ref(), &Job::default())
        {
            return Err(error);
        }
        Ok(())
    }

    fn history_file(&self) -> u64 {
        *lock(&self.history_file).get_or_insert_with(history::now_ms)
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn set_secret(&self, provider: &str, key: &str, value: &str) -> Result<()> {
        self.secrets.set(&secret_key(provider, key), value)
    }

    /// The options of `d` with its stored secrets. Without a system keychain (Linux with no Secret
    /// Service) those without secrets, so Settings still opens.
    pub fn options_shown(&self, s: &Settings, d: &Descriptor) -> Options {
        s.options_for(d, self.secrets.as_ref())
            .unwrap_or_else(|_| s.options.get(d.id).cloned().unwrap_or_default())
    }

    /// How ready `p` is for the languages of `s`, counting the `detector` a Start prepares with it.
    pub fn readiness(
        &self,
        s: &Settings,
        p: &dyn Provider,
        detector: Option<&dyn Provider>,
        options: &Options,
    ) -> Readiness {
        let job = job(&s.source_language, &s.target_language, options);
        to_prepare(p, detector, &job).readiness(&job)
    }

    pub fn detector(&self) -> Option<&dyn Provider> {
        self.registry
            .detector
            .as_deref()
            .map(|d| d as &dyn Provider)
    }

    fn prepare(&self, provider: &dyn Provider, job: &Job) -> Result<()> {
        let readiness = provider.readiness(job);
        if !matches!(readiness, Readiness::NeedsDownload { .. }) {
            return readiness.into_result();
        }
        let name = provider.descriptor().name.to_owned();
        let can_halt = provider.can_halt();
        let report = |progress| {
            self.set_status(Status::Preparing {
                name: name.clone(),
                progress,
                can_halt,
            });
        };
        provider.prepare(job, &Progress::new(&report, &self.start_halt))?;
        self.set_status(Status::Starting);
        provider.readiness(job).into_result()
    }

    fn tells_voices_apart(&self, plan: &Plan) -> bool {
        plan.sources
            .iter()
            .filter_map(|id| self.registry.source(id).ok())
            .any(|source| session::tells_apart(&self.registry, plan, source.origin()))
    }

    /// Starts the speaker model download when one is missing. True until they are all here.
    fn speakers_missing(&self, level: Speakers) -> bool {
        let missing = self
            .registry
            .speaker_models(level)
            .into_iter()
            .any(needs_download);
        if !missing {
            self.forget_failed_download();
            return false;
        }
        match self.speakers.when_missing() {
            Missing::Fetch => self.fetch_speakers(level),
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
    fn fetch_speakers(&self, level: Speakers) {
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
        self.start_halt.ask(halt);
        if halt == Halt::Pause || !matches!(self.status(), Status::Paused { .. }) {
            return Ok(());
        }
        // Held so no Start runs meanwhile; a Resume may have started one before it was had.
        let _session = lock(&self.session);
        if !matches!(self.status(), Status::Paused { .. }) {
            return Ok(());
        }
        self.discard_paused_start()
    }

    /// With the halt on Cancel, the paused download throws its part away before any request.
    fn discard_paused_start(&self) -> Result<()> {
        let plan = self.settings().plan(&self.registry, self.secrets.as_ref());
        let discarded = plan.and_then(|plan| self.prepare_models(&plan));
        self.set_status(Status::Idle);
        match discarded {
            Ok(()) | Err(Error::Cancelled(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn halt_speakers_download(&self, halt: Halt) {
        if self.speakers.halt(halt) {
            self.fetch_speakers(self.settings().speakers);
        }
    }

    /// Goes on with a paused download.
    pub fn resume_download(&self, target: DownloadTarget) -> Result<()> {
        if target == DownloadTarget::Start {
            return self.start();
        }
        self.speakers.resume();
        self.speakers_missing(self.settings().speakers);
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
        if self.speakers_missing(level) {
            return Ok(());
        }
        self.reopen()
    }

    /// Stops and starts a running session under one lock, so it is built again from the settings
    /// and models, and goes on saving into the same history file. A Stop asked for meanwhile wins.
    fn reopen(&self) -> Result<()> {
        let mut session = lock(&self.session);
        if session.is_none() {
            return Ok(());
        }
        let stops = self.stops_asked.load(SeqCst);
        let stop_asked = || self.stops_asked.load(SeqCst) != stops;
        self.stop_locked(&mut session);
        let started = if stop_asked() {
            Ok(())
        } else {
            self.start_locked(&mut session)
        };
        if stop_asked() {
            self.stop_locked(&mut session);
        }
        drop(session);
        self.remember_heard_language();
        started
    }

    pub fn stop(&self) {
        self.stops_asked.fetch_add(1, SeqCst);
        // A Start waiting for a download holds the lock until the download pauses.
        self.start_halt.ask(Halt::Pause);
        self.stop_locked(&mut lock(&self.session));
        self.remember_heard_language();
    }

    fn stop_locked(&self, session: &mut Option<Session>) {
        if let Some(s) = session.take() {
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
        // A reopen under way hears such a press as Stop.
        let running = match self.session.try_lock() {
            Ok(s) => s.is_some(),
            Err(TryLockError::Poisoned(e)) => e.into_inner().is_some(),
            Err(TryLockError::WouldBlock) => {
                self.stops_asked.fetch_add(1, SeqCst);
                self.start_halt.ask(Halt::Pause);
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
            self.reopen()?;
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

fn needs_download(model: &dyn Provider) -> bool {
    matches!(
        model.readiness(&Job::default()),
        Readiness::NeedsDownload { .. }
    )
}

fn fetch(model: &dyn Provider, progress: &Progress) -> Result<()> {
    let job = Job::default();
    if needs_download(model) {
        model.prepare(&job, progress)?;
    }
    model.readiness(&job).into_result()
}
