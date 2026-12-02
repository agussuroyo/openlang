//! What the Rust side tells the windows: each event's name with the type it carries, in one place.
//! The windows' `Events` type is generated from this list (`bindings.rs`).

use std::marker::PhantomData;

use openlang_core::{
    Error, Result,
    domain::{EventBody, SessionEvent},
    ports::EventSink,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::{
    engine::{Download, Status},
    history::Saved,
    placement::Edge,
    settings::Settings,
    windows::Floating,
};

/// An event the windows listen to, named once, carrying a `T`.
pub struct Event<T> {
    pub name: &'static str,
    payload: PhantomData<fn(&T)>,
}

impl<T: Serialize> Event<T> {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            payload: PhantomData,
        }
    }

    /// To every window.
    pub fn emit(&self, app: &AppHandle, payload: &T) -> tauri::Result<()> {
        app.emit(self.name, payload)
    }

    pub fn emit_to(&self, app: &AppHandle, window: &str, payload: &T) -> tauri::Result<()> {
        app.emit_to(window, self.name, payload)
    }
}

macro_rules! events {
    ($($(#[$doc:meta])* $event:ident: $payload:ty = $name:literal;)*) => {
        $($(#[$doc])* pub const $event: Event<$payload> = Event::new($name);)*

        /// Each event's name with the TypeScript type of what it carries.
        #[cfg(test)]
        pub fn all(cfg: &ts_rs::Config) -> Vec<(&'static str, String)> {
            vec![$(($name, <$payload as ts_rs::TS>::name(cfg))),*]
        }

        /// Visits the type each event carries.
        #[cfg(test)]
        pub fn visit(v: &mut impl ts_rs::TypeVisitor) {
            $(v.visit::<$payload>();)*
        }
    };
}

events! {
    STATUS: Status = "status";
    SETTINGS: Settings = "settings";
    /// Transcripts and translations to the caption, the rest to the island.
    SESSION: SessionEvent = "session";
    /// A model that downloads while captions go on; `null` once it is done.
    DOWNLOAD: Option<Download> = "download";
    /// The sample caption Settings shows, on or off.
    PREVIEW: bool = "preview";
    /// The screen edges the island is anchored to, so it grows away from them.
    EDGES: (Edge, Edge) = "edges";
    /// A line just saved, for the history window to show while the session runs.
    HISTORY_LINE: Saved = "history_line";
}

/// Sends each session event to the window that shows it: words to the caption, the rest to the island.
pub struct SessionWindows(pub AppHandle);

impl EventSink for SessionWindows {
    fn accept(&self, event: &SessionEvent) -> Result<()> {
        let target = match event.body {
            EventBody::Transcript(_) | EventBody::Translation(_) => Floating::Caption,
            _ => Floating::Island,
        };
        SESSION
            .emit_to(&self.0, target.label(), event)
            .map_err(|e| Error::Provider(format!("window: {e}")))
    }
}
