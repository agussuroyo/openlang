//! Owns the running session and tells the windows what it is doing.

use std::{
    cell::Cell,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
};

use openlang_core::{
    Error, Result,
    auto_language::to_prepare,
    domain::{EventBody, SessionEvent, Speakers},
    ports::{EventSink, Halt, HaltFlag, Job, Progress, Provider, Readiness, SecretStore},
    registry::{Registry, check_consent},
    session::{self, Plan, Session},
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    commands::Shared,
    history, hotkey,
    settings::{Settings, SettingsFile},
    windows::{self, Floating},
};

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
    pub registry: Registry,
    pub secrets: Box<dyn SecretStore>,
    file: SettingsFile,
    settings: Mutex<Settings>,
    /// Held while a change is read, saved and announced, so a change built on what it read can never
    /// undo another made meanwhile, and windows hear changes in the order they were made.
    writing: Mutex<()>,
    status: Mutex<Status>,
    /// Held while starting or stopping, so the two never overlap.
    session: Mutex<Option<Session>>,
    /// Counts the Stops people asked for, so a reopen under way never starts again after one.
    stops_asked: AtomicU64,
    /// The language of the last final transcript of the running session.
    heard: Arc<Mutex<Option<String>>>,
    history: history::Store,
    app: AppHandle,
    /// Set while the speaker models download, so only one download runs.
    fetching_speakers: AtomicBool,
    /// Pauses or cancels the download a Start waits for.
    start_halt: HaltFlag,
    /// Pauses or cancels the speaker model download.
    speakers_halt: HaltFlag,
    /// How far the speaker models got when paused; a new Start does not go on with them by itself.
    speakers_paused: Mutex<Option<f32>>,
    /// Set when the running session went without speakers because their models were missing.
    speakers_waiting: AtomicBool,
    /// Whether the history writer saves lines; follows the settings without a restart.
    saving_history: Arc<AtomicBool>,
    /// The history file of the running session's conversation.
    history_file: Mutex<Option<u64>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Windows(AppHandle);

impl EventSink for Windows {
    fn accept(&self, event: &SessionEvent) -> Result<()> {
        let target = match event.body {
            EventBody::Transcript(_) | EventBody::Translation(_) => Floating::Caption,
            _ => Floating::Island,
        };
        self.0
            .emit_to(target.label(), "session", event)
            .map_err(|e| Error::Provider(format!("window: {e}")))
    }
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
    ) -> Self {
        let settings = file.load(&registry);
        let saving_history = Arc::new(AtomicBool::new(settings.history.save));
        let settings = Mutex::new(settings);
        Self {
            registry,
            secrets,
            file,
            settings,
            writing: Mutex::new(()),
            status: Mutex::new(Status::Idle),
            session: Mutex::new(None),
            stops_asked: AtomicU64::new(0),
            heard: Arc::default(),
            history,
            app,
            fetching_speakers: AtomicBool::new(false),
            start_halt: HaltFlag::default(),
            speakers_halt: HaltFlag::default(),
            speakers_paused: Mutex::new(None),
            speakers_waiting: AtomicBool::new(false),
            saving_history,
            history_file: Mutex::new(None),
        }
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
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
        if session.is_some() {
            return Ok(());
        }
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
        match (&error, self.status()) {
            (Error::Paused(_), Status::Preparing { name, progress, .. }) if !stopped => {
                self.set_status(Status::Paused { name, progress });
            }
            (Error::Paused(_) | Error::Cancelled(_), _) => self.set_status(Status::Idle),
            _ => self.set_status(Status::Error {
                error: error.clone(),
            }),
        }
        Err(error)
    }

    fn open(&self) -> Result<Session> {
        let settings = self.settings();
        let mut plan = settings.plan(&self.registry, self.secrets.as_ref())?;
        self.prepare_models(&plan)?;
        let tells_apart = self.tells_voices_apart(&plan);
        if !tells_apart && !self.fetching_speakers.load(SeqCst) {
            // A failed download shown earlier no longer matters.
            self.show_download(None);
        }
        // Set before the check, so a download ending meanwhile still reopens this session.
        self.speakers_waiting.store(tells_apart, SeqCst);
        // Never waited for: captions start unlabelled, and the session reopens once they are here.
        let speakers_waiting = tells_apart && self.speakers_missing(plan.speakers);
        self.speakers_waiting.store(speakers_waiting, SeqCst);
        if speakers_waiting {
            plan.speakers = Speakers::Off;
        }
        let mut sinks: Vec<Arc<dyn EventSink>> = vec![
            Arc::new(Windows(self.app.clone())),
            Arc::new(HeardLanguage(self.heard.clone())),
        ];
        let file = self.history_file();
        sinks.push(Arc::new(history::writer(
            &self.app,
            self.history.clone(),
            file,
            self.saving_history.clone(),
        )));
        Session::start(&self.registry, &plan, sinks, &[])
    }

    /// Downloads what the preferred providers of `plan` still miss.
    fn prepare_models(&self, plan: &Plan) -> Result<()> {
        let job = |options: &openlang_core::ports::Options| Job {
            source: plan.source_language.clone(),
            target: plan.target_language.clone(),
            options: options.clone(),
        };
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

    pub fn detector(&self) -> Option<&dyn Provider> {
        self.registry
            .detector
            .as_deref()
            .map(|d| d as &dyn Provider)
    }

    fn prepare(&self, provider: &dyn Provider, job: &Job) -> Result<()> {
        if !matches!(provider.readiness(job), Readiness::NeedsDownload { .. }) {
            return provider.readiness(job).into_result();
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

    /// True when a source of `plan` gets a speaker stage.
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
        if !missing && !self.fetching_speakers.load(SeqCst) {
            // A failure shown earlier no longer matters.
            self.show_download(None);
        }
        if !missing {
            return false;
        }
        if let Some(progress) = *lock(&self.speakers_paused) {
            self.show_download(Some(Download::speakers(progress, None, true)));
            return true;
        }
        self.fetch_speakers(level, None);
        true
    }

    /// Downloads the speaker models on their own thread, unless they already download.
    /// `halt` is asked before the download begins: a Cancel throws away a paused one.
    fn fetch_speakers(&self, level: Speakers, halt: Option<Halt>) {
        if self.fetching_speakers.swap(true, SeqCst) {
            return;
        }
        match halt {
            Some(halt) => self.speakers_halt.ask(halt),
            None => self.speakers_halt.clear(),
        }
        *lock(&self.speakers_paused) = None;
        let app = self.app.clone();
        std::thread::spawn(move || fetch_speakers(&app, level));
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
        if !matches!(self.status(), Status::Paused { .. }) {
            self.start_halt.ask(halt);
            return Ok(());
        }
        if halt == Halt::Pause {
            return Ok(());
        }
        // Held so no Start runs meanwhile. A Cancel asked before the download throws its part away.
        let _session = lock(&self.session);
        // A Resume may have started a session before the lock was had.
        if !matches!(self.status(), Status::Paused { .. }) {
            return Ok(());
        }
        self.start_halt.ask(Halt::Cancel);
        let plan = self.settings().plan(&self.registry, self.secrets.as_ref());
        let discarded = plan.and_then(|plan| self.prepare_models(&plan));
        self.set_status(Status::Idle);
        match discarded {
            Ok(()) | Err(Error::Cancelled(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn halt_speakers_download(&self, halt: Halt) {
        if self.fetching_speakers.load(SeqCst) {
            self.speakers_halt.ask(halt);
            return;
        }
        if halt == Halt::Pause || lock(&self.speakers_paused).is_none() {
            return;
        }
        self.fetch_speakers(self.settings().speakers, Some(Halt::Cancel));
    }

    /// Goes on with a paused download.
    pub fn resume_download(&self, target: DownloadTarget) -> Result<()> {
        if target == DownloadTarget::Start {
            return self.start();
        }
        *lock(&self.speakers_paused) = None;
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
        if level == Speakers::Off || !self.speakers_waiting.load(SeqCst) {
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
        // A reopen under way hears such a press as Stop. A Cancel of a paused Start runs nothing
        // to stop, and a Pause would keep the part it throws away, so there the press is ignored.
        let running = match self.session.try_lock() {
            Ok(s) => s.is_some(),
            Err(TryLockError::Poisoned(e)) => e.into_inner().is_some(),
            Err(TryLockError::WouldBlock) if matches!(self.status(), Status::Paused { .. }) => {
                return;
            }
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

    /// Changes the settings from their current value. Never call it on the main thread: replacing the
    /// shortcut may need that thread while another change waits here.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        let (old, new) = {
            let _writing = lock(&self.writing);
            let old = self.settings();
            let mut new = old.clone();
            change(&mut new);
            if new == old {
                return Ok(());
            }
            let rekey = old.hotkey != new.hotkey;
            if rekey {
                hotkey::replace(&self.app, Some(&old.hotkey), &new.hotkey)?;
            }
            if let Err(e) = self.file.save(&new) {
                // The shortcut in use must stay the one the settings name.
                if rekey {
                    let _ = hotkey::replace(&self.app, Some(&new.hotkey), &old.hotkey);
                }
                return Err(e);
            }
            *lock(&self.settings) = new.clone();
            self.saving_history.store(new.history.save, SeqCst);
            let _ = self.app.emit("settings", &new);
            (old, new)
        };
        // Outside the lock, placing windows may wait for the main thread; it reads the newest settings.
        windows::arrange(&self.app, &self.settings());
        // Each call adds or removes a native view, so only when the switch moved.
        if old.subtitle.backdrop != new.subtitle.backdrop {
            windows::backdrop(&self.app, new.subtitle.backdrop);
        }
        if old.pipeline_differs(&new) {
            self.reopen()?;
        }
        Ok(())
    }
}

fn needs_download(model: &dyn Provider) -> bool {
    matches!(
        model.readiness(&Job::default()),
        Readiness::NeedsDownload { .. }
    )
}

const SPEAKER_MODELS: &str = "speaker models";

impl Download {
    fn speakers(progress: f32, error: Option<Error>, paused: bool) -> Self {
        Self {
            name: SPEAKER_MODELS.into(),
            progress,
            error,
            paused,
        }
    }
}

/// Downloads the speaker models, then reopens a running session so its speaker stage joins.
fn fetch_speakers(app: &AppHandle, level: Speakers) {
    let Some(engine) = app.try_state::<Shared>().map(|s| s.inner().clone()) else {
        return;
    };
    let models = engine.registry.speaker_models(level);
    let shown = Cell::new(0.0);
    let shown_percent = Cell::new(None);
    // One percent for all models, sent only when it moves.
    let show = |progress: f32| {
        shown.set(progress);
        let percent = (progress * 100.0) as u32;
        if shown_percent.replace(Some(percent)) == Some(percent) {
            return;
        }
        engine.show_download(Some(Download::speakers(progress, None, false)));
    };
    let progress = Progress::new(&show, &engine.speakers_halt);
    let share = 1.0 / models.len().max(1) as f32;
    let fetched = models.iter().enumerate().try_for_each(|(done, model)| {
        progress.part(done as f32 * share, share, |part| fetch(*model, part))
    });
    engine.fetching_speakers.store(false, SeqCst);
    match fetched {
        Ok(()) => {
            engine.show_download(None);
            // A failed start is already visible as a status.
            drop(engine.join_speakers());
        }
        Err(Error::Paused(_)) => {
            *lock(&engine.speakers_paused) = Some(shown.get());
            engine.show_download(Some(Download::speakers(shown.get(), None, true)));
        }
        Err(Error::Cancelled(_)) => engine.show_download(None),
        Err(error) => engine.show_download(Some(Download::speakers(0.0, Some(error), false))),
    }
}

fn fetch(model: &dyn Provider, progress: &Progress) -> Result<()> {
    let job = Job::default();
    if needs_download(model) {
        model.prepare(&job, progress)?;
    }
    model.readiness(&job).into_result()
}
