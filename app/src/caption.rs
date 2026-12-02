//! The caption window's size: its page asks for the height its lines need, people choose the width.

use std::{
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

use tauri::{AppHandle, Manager, State};

use crate::{engine::Shared, windows};

/// How long people stop resizing before the width is kept.
const SETTLED: Duration = Duration::from_millis(400);

/// The caption page asks for the height its lines need.
#[tauri::command]
pub fn fit_caption(app: AppHandle, engine: State<'_, Shared>, height: f64) {
    windows::fit_caption(&app, height);
    windows::arrange(&app, &engine.settings());
}

/// Hears every resize of the caption; one thread keeps the width once they settle.
pub struct Resizes(mpsc::Sender<()>);

impl Resizes {
    pub fn watch(app: &AppHandle) -> Self {
        let (resized, resizes) = mpsc::channel();
        let app = app.clone();
        std::thread::spawn(move || {
            while resizes.recv().is_ok() {
                loop {
                    match resizes.recv_timeout(SETTLED) {
                        Ok(()) => {}
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                keep_width(&app);
            }
        });
        Self(resized)
    }

    pub fn resized(&self) {
        // Fails only once the thread is gone with the app.
        let _ = self.0.send(());
    }
}

/// The one place the caption's width is saved, with where it now is; a change under a point is no
/// change, so the page fitting the height saves nothing.
fn keep_width(app: &AppHandle) {
    let Some(width) = windows::caption_width(app) else {
        return;
    };
    let engine = app.state::<Shared>();
    let moved = |saved: f64| (width - saved).abs() > 1.0;
    if !moved(engine.settings().caption_width) {
        return;
    }
    let place = windows::caption_place(app);
    let kept = engine.update(|s| {
        if !moved(s.caption_width) {
            return;
        }
        s.caption_width = width;
        if let Some(place) = place {
            s.caption_place = place;
        }
    });
    if let Err(error) = kept {
        eprintln!("caption size: {error}");
    }
}
