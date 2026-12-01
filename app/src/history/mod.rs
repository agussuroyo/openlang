//! Saved conversations. The commands only reach `store`; `writer` fills it while a session runs.

mod store;
mod writer;

use std::sync::{Arc, atomic::AtomicBool};

use openlang_core::{Error, Result};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use store::{Entry, Summary};
pub use store::{Store, now_ms};
pub use writer::Writer;

use crate::{commands::background, windows::HISTORY};

/// A line just saved, for the history window to show while the session runs.
#[derive(Clone, Serialize)]
struct Saved<'a> {
    session: String,
    line: &'a Entry,
}

/// Saves a session into the conversation `file` while `saving` is set; the history window, when
/// open, hears each line.
pub fn writer(app: &AppHandle, store: Store, file: u64, saving: Arc<AtomicBool>) -> Writer {
    let app = app.clone();
    Writer::start(store, file, saving, move |session, line| {
        let saved = Saved {
            session: session.to_string(),
            line,
        };
        let _ = app.emit_to(HISTORY.label, "history_line", saved);
    })
}

fn store(state: &State<'_, Store>) -> Store {
    state.inner().clone()
}

#[tauri::command]
pub async fn history_sessions(state: State<'_, Store>) -> Result<Vec<Summary>> {
    let s = store(&state);
    background(move || s.sessions()).await
}

#[tauri::command]
pub async fn history_read(state: State<'_, Store>, id: String) -> Result<Vec<Entry>> {
    let s = store(&state);
    background(move || s.read(&id)).await
}

#[tauri::command]
pub async fn history_delete(state: State<'_, Store>, id: String) -> Result<()> {
    let s = store(&state);
    background(move || s.delete(&id)).await
}

#[tauri::command]
pub async fn history_delete_all(state: State<'_, Store>) -> Result<()> {
    let s = store(&state);
    background(move || s.delete_all()).await
}

/// Saves the text the window wrote into the Downloads folder; returns where it went.
#[tauri::command]
pub async fn history_export(
    app: AppHandle,
    state: State<'_, Store>,
    id: String,
    text: String,
) -> Result<String> {
    let dir = app
        .path()
        .download_dir()
        .map_err(|e| Error::Config(format!("no Downloads folder: {e}")))?;
    let s = store(&state);
    background(move || s.export(&dir, &id, &text).map(|p| p.display().to_string())).await
}
