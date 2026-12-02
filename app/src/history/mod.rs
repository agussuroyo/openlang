//! Saved conversations. The commands only reach `store`; `writer` fills it while a session runs.

mod store;
mod writer;

use openlang_core::{Error, Result};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

pub use store::{Entry, Store, Summary, now_ms};
pub use writer::Writer;

use crate::background::background;

/// A line just saved, for the history window to show while the session runs.
#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "SavedLine"))]
pub struct Saved {
    /// The id of its session.
    pub session: String,
    pub line: Entry,
}

#[tauri::command]
pub async fn history_sessions(state: State<'_, Store>) -> Result<Vec<Summary>> {
    let s = state.inner().clone();
    background(move || s.sessions()).await
}

#[tauri::command]
pub async fn history_read(state: State<'_, Store>, id: String) -> Result<Vec<Entry>> {
    let s = state.inner().clone();
    background(move || s.read(&id)).await
}

#[tauri::command]
pub async fn history_delete(state: State<'_, Store>, id: String) -> Result<()> {
    let s = state.inner().clone();
    background(move || s.delete(&id)).await
}

#[tauri::command]
pub async fn history_delete_all(state: State<'_, Store>) -> Result<()> {
    let s = state.inner().clone();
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
    let s = state.inner().clone();
    background(move || s.export(&dir, &id, &text).map(|p| p.display().to_string())).await
}
