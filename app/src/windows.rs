use std::sync::Mutex;

use openlang_core::{Error, Result};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, PhysicalPosition, PhysicalSize, State,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    window::{Effect, EffectState, EffectsBuilder},
};

use crate::{
    engine::Shared,
    events,
    lock::lock,
    placement::{self, Edge, Monitor, Place, Rect},
    settings::Settings,
    unattended,
};

/// The caption's size before people resize it, in points: the twin of its width and height in
/// `tauri.conf.json` (checked by a test).
pub const CAPTION_SIZE: (f64, f64) = (480.0, 120.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Floating {
    Caption,
    Island,
}

impl Floating {
    #[cfg(target_os = "macos")]
    const ALL: [Self; 2] = [Self::Caption, Self::Island];

    pub fn label(self) -> &'static str {
        match self {
            Self::Caption => "caption",
            Self::Island => "island",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Caption, Self::Island]
            .into_iter()
            .find(|f| f.label() == label)
    }

    fn place(self, s: &Settings) -> &Place {
        match self {
            Self::Caption => &s.caption_place,
            Self::Island => &s.island_place,
        }
    }

    fn window(self, app: &AppHandle) -> Option<WebviewWindow> {
        app.get_webview_window(self.label())
    }

    /// People choose the caption's width and its page its height; the island's page asks for both.
    fn size(self, app: &AppHandle, s: &Settings) -> (f64, f64) {
        let desk = app.state::<Desk>();
        match self {
            Self::Caption => (s.caption_width, *lock(&desk.caption_height)),
            Self::Island => *lock(&desk.island),
        }
    }
}

/// What the pages asked for and where a running drag began.
pub struct Desk {
    island: Mutex<(f64, f64)>,
    caption_height: Mutex<f64>,
    drag: Mutex<Option<(Floating, Rect)>>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            island: Mutex::default(),
            caption_height: Mutex::new(CAPTION_SIZE.1),
            drag: Mutex::default(),
        }
    }
}

/// Windows places windows in pixels across displays of different scales; macOS and Linux in
/// points. See `placement`.
const IN_PIXELS: bool = cfg!(windows);

/// Desktop units per point for something drawn at `scale`.
fn units(scale: f64) -> f64 {
    if IN_PIXELS { scale } else { 1.0 }
}

fn monitors(app: &AppHandle) -> Vec<Monitor> {
    let main = app
        .primary_monitor()
        .ok()
        .flatten()
        .and_then(|m| m.name().cloned());
    let mut all: Vec<Monitor> = Vec::new();
    // An error reads as no display, as while every display sleeps: nothing is placed until the
    // next look.
    for m in app.available_monitors().unwrap_or_default() {
        let (area, scale) = (m.work_area(), m.scale_factor());
        let per = scale / units(scale);
        let at = area.position.to_logical::<f64>(per);
        let size = area.size.to_logical::<f64>(per);
        let area = Rect {
            x: at.x,
            y: at.y,
            w: size.width,
            h: size.height,
        };
        // Linux names a display by its model, so two of the same kind need telling apart.
        let name = m.name().cloned().map(|n| {
            if all.iter().any(|o| o.name.as_ref() == Some(&n)) {
                format!("{n} at {},{}", area.x, area.y)
            } else {
                n
            }
        });
        all.push(Monitor {
            name,
            area,
            scale: units(scale),
        });
    }
    // The main display first; without one (some Wayland setups), the one at the origin.
    all.sort_by_key(|m| match &main {
        Some(_) => m.name != main,
        None => (m.area.x, m.area.y) != (0.0, 0.0),
    });
    all
}

fn rect(w: &WebviewWindow) -> Option<Rect> {
    let scale = w.scale_factor().ok()?;
    let per = scale / units(scale);
    let at = w.outer_position().ok()?.to_logical::<f64>(per);
    let size = w.inner_size().ok()?.to_logical::<f64>(per);
    Some(Rect {
        x: at.x,
        y: at.y,
        w: size.width,
        h: size.height,
    })
}

fn put(w: &WebviewWindow, r: Rect) {
    let sized = if IN_PIXELS {
        w.set_size(PhysicalSize::new(r.w.round() as u32, r.h.round() as u32))
    } else {
        w.set_size(LogicalSize::new(r.w, r.h))
    };
    unattended::report("window size", sized);
    move_to(w, r);
}

fn move_to(w: &WebviewWindow, r: Rect) {
    let moved = if IN_PIXELS {
        w.set_position(PhysicalPosition::new(
            r.x.round() as i32,
            r.y.round() as i32,
        ))
    } else {
        w.set_position(LogicalPosition::new(r.x, r.y))
    };
    unattended::report("window place", moved);
}

pub fn arrange(app: &AppHandle, s: &Settings) {
    if lock(&app.state::<Desk>().drag).is_some() {
        return;
    }
    let screens = monitors(app);
    let caption = s
        .caption_place
        .resolve(Floating::Caption.size(app, s), &screens);
    if let (Some(w), Some(r)) = (Floating::Caption.window(app), caption) {
        unattended::report("click through", w.set_ignore_cursor_events(s.click_through));
        put(&w, r);
    }
    if let (Some(w), Some(mut r)) = (
        Floating::Island.window(app),
        s.island_place
            .resolve(Floating::Island.size(app, s), &screens),
    ) {
        if let Some(c) = caption {
            r = placement::beside(r, c, &screens);
        }
        put(&w, r);
        let (h, v) = s.island_place.edges();
        let sent = events::EDGES.emit_to(app, Floating::Island.label(), &(h, v));
        unattended::report("edges", sent);
    }
}

/// Puts the windows back when a display is plugged, unplugged, resized or wakes up. While every
/// display sleeps the list is empty and nothing can be placed.
pub fn watch_displays(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let mut known = Vec::new();
        loop {
            let now = monitors(&app);
            if !now.is_empty() && now != known {
                known = now;
                arrange(&app, &app.state::<Shared>().settings());
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
}

#[tauri::command]
pub fn resize_island(app: AppHandle, engine: State<'_, Shared>, width: f64, height: f64) {
    *lock(&app.state::<Desk>().island) = (width, height);
    arrange(&app, &engine.settings());
}

#[tauri::command]
pub fn set_visible(app: AppHandle, window: Floating, visible: bool) {
    if let Some(w) = window.window(&app) {
        unattended::report("window shown", if visible { w.show() } else { w.hide() });
    }
}

#[tauri::command]
pub fn drag_start(app: AppHandle, window: Floating) {
    if let Some(r) = window.window(&app).as_ref().and_then(rect) {
        *lock(&app.state::<Desk>().drag) = Some((window, r));
    }
}

#[tauri::command]
pub fn drag_move(app: AppHandle, dx: f64, dy: f64) {
    let Some((which, from)) = *lock(&app.state::<Desk>().drag) else {
        return;
    };
    let Some(w) = which.window(&app) else {
        return;
    };
    // The page measures the drag in points.
    let per = units(w.scale_factor().unwrap_or(1.0));
    let moved = Rect {
        x: from.x + dx * per,
        y: from.y + dy * per,
        ..from
    };
    move_to(&w, placement::snap(moved, &monitors(&app)));
}

/// Ends a drag and returns the new place to remember.
pub fn drag_end(app: &AppHandle) -> Option<(Floating, Place)> {
    let (which, _) = lock(&app.state::<Desk>().drag).take()?;
    let r = which.window(app).as_ref().and_then(rect)?;
    Some((which, Place::dropped(r, &monitors(app))?))
}

/// Fixes the caption's height; its width stays free to resize.
pub fn fit_caption(app: &AppHandle, height: f64) {
    *lock(&app.state::<Desk>().caption_height) = height;
    let min_width = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == Floating::Caption.label())
        .and_then(|w| w.min_width)
        .unwrap_or_default();
    if let Some(w) = Floating::Caption.window(app) {
        let least = w.set_min_size(Some(LogicalSize::new(min_width, height)));
        unattended::report("caption height", least);
        let most = w.set_max_size(Some(LogicalSize::new(f64::from(u16::MAX), height)));
        unattended::report("caption height", most);
    }
}

/// Corner radius of the blur behind subtitles; `--backdrop-radius` in `ui/src/shared/tokens.css` is
/// its twin (checked by a test).
const BACKDROP_RADIUS: f64 = 10.0;

/// Puts the system blur behind the caption, or takes it away. Linux has none; the page's tint stands alone there.
pub fn backdrop(app: &AppHandle, on: bool) {
    let Some(w) = Floating::Caption.window(app) else {
        return;
    };
    let effects = on.then(|| {
        EffectsBuilder::new()
            .effect(if cfg!(windows) {
                Effect::Acrylic
            } else {
                Effect::HudWindow
            })
            // The caption never takes focus, so the blur must not wait for it.
            .state(EffectState::Active)
            .radius(BACKDROP_RADIUS)
            .build()
    });
    unattended::report("backdrop", w.set_effects(effects));
}

/// The caption's width in points.
pub fn caption_width(app: &AppHandle) -> Option<f64> {
    let w = Floating::Caption.window(app)?;
    let size = w
        .inner_size()
        .ok()?
        .to_logical::<f64>(w.scale_factor().ok()?);
    Some(size.width)
}

/// Where the caption is now, as a place to remember.
pub fn caption_place(app: &AppHandle) -> Option<Place> {
    let r = Floating::Caption.window(app).as_ref().and_then(rect)?;
    Place::dropped(r, &monitors(app))
}

/// A preset applies to the display the window is on now.
pub fn preset(app: &AppHandle, which: Floating, s: &Settings, h: Edge, v: Edge) -> Place {
    let screens = monitors(app);
    let now = which
        .place(s)
        .resolve(which.size(app, s), &screens)
        .and_then(|r| placement::nearest(r, &screens));
    Place::Preset {
        h,
        v,
        monitor: now.and_then(|m| m.name.clone()),
    }
}

/// A window built when needed and destroyed on close, so it costs no memory meanwhile.
pub struct Page {
    pub label: &'static str,
    title: &'static str,
    size: (f64, f64),
    min: (f64, f64),
}

pub const SETTINGS: Page = Page {
    label: "settings",
    title: "OpenLang Settings",
    size: (760.0, 600.0),
    min: (640.0, 480.0),
};

pub const HISTORY: Page = Page {
    label: "history",
    title: "OpenLang History",
    size: (820.0, 620.0),
    min: (560.0, 420.0),
};

/// Shows the page, building it first when needed. Returns the window when it was just built.
fn show_page(app: &AppHandle, page: &Page) -> Result<Option<WebviewWindow>> {
    let fail = |e: tauri::Error| Error::Config(e.to_string());
    let (window, built) = match app.get_webview_window(page.label) {
        Some(w) => (w, false),
        None => {
            let url = WebviewUrl::App(format!("{}/index.html", page.label).into());
            let window = blend_title_bar(WebviewWindowBuilder::new(app, page.label, url))
                .title(page.title)
                .inner_size(page.size.0, page.size.1)
                .min_inner_size(page.min.0, page.min.1)
                .build()
                .map_err(fail)?;
            (window, true)
        }
    };
    window.show().map_err(fail)?;
    window.set_focus().map_err(fail)?;
    Ok(built.then_some(window))
}

pub fn show_settings(app: &AppHandle) -> Result<()> {
    if let Some(window) = show_page(app, &SETTINGS)? {
        // The page cannot be trusted to say goodbye, so the sample caption it asked for ends here.
        let app = app.clone();
        window.on_window_event(move |e| {
            if matches!(e, tauri::WindowEvent::Destroyed) {
                preview(app.clone(), false);
            }
        });
    }
    Ok(())
}

pub fn show_history(app: &AppHandle) -> Result<()> {
    show_page(app, &HISTORY).map(drop)
}

type Builder<'a> = WebviewWindowBuilder<'a, tauri::Wry, AppHandle>;

/// macOS draws the window buttons over the page. Other systems keep their own title bar.
#[cfg(target_os = "macos")]
fn blend_title_bar(builder: Builder) -> Builder {
    builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
}

#[cfg(not(target_os = "macos"))]
fn blend_title_bar(builder: Builder) -> Builder {
    builder
}

/// Shows or removes the sample caption that lets people see where subtitles will be.
#[tauri::command]
pub fn preview(app: AppHandle, on: bool) {
    let sent = events::PREVIEW.emit_to(&app, Floating::Caption.label(), &on);
    unattended::report("preview", sent);
}

/// Keeps the floating windows above other apps, including their full-screen spaces.
#[cfg(target_os = "macos")]
pub fn float(app: &AppHandle) {
    use objc2_app_kit::{NSStatusWindowLevel, NSWindow, NSWindowCollectionBehavior as B};
    for w in Floating::ALL.iter().filter_map(|f| f.window(app)) {
        let Ok(raw) = w.ns_window() else { continue };
        // SAFETY: runs on the main thread during setup; both windows live as long as the app.
        let window = unsafe { &*raw.cast::<NSWindow>() };
        window.setCollectionBehavior(
            B::CanJoinAllSpaces | B::FullScreenAuxiliary | B::Stationary | B::IgnoresCycle,
        );
        window.setLevel(NSStatusWindowLevel);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn float(_: &AppHandle) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caption_starts_at_its_configured_size() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows = config["app"]["windows"].as_array().unwrap();
        let caption = windows.iter().find(|w| w["label"] == "caption").unwrap();
        let size = (caption["width"].as_f64(), caption["height"].as_f64());
        assert_eq!(size, (Some(CAPTION_SIZE.0), Some(CAPTION_SIZE.1)));
    }

    #[test]
    fn the_page_rounds_the_tint_like_the_blur() {
        let tokens = include_str!("../../ui/src/shared/tokens.css");
        assert!(tokens.contains(&format!("--backdrop-radius: {BACKDROP_RADIUS}px;")));
    }
}
