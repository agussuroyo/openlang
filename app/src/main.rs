#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod background;
#[cfg(test)]
mod bindings;
mod caption;
mod commands;
mod engine;
mod events;
mod history;
mod hotkey;
mod lock;
mod modules;
mod placement;
mod settings;
mod shell;
mod unattended;
mod windows;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

use tauri::{
    Manager, RunEvent, WindowEvent, Wry,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
};
use tauri_plugin_global_shortcut::{Builder as Shortcuts, ShortcutState};
use windows::Floating;

/// The identifier before `dev.openlang.desktop`; its folders are moved over once.
const OLD_IDENTIFIER: &str = "dev.openlang.app";
/// Where the system keychain keeps provider keys. It stays the same, so stored keys survive.
const KEYCHAIN: &str = "dev.openlang.app";

fn open_settings(app: &tauri::AppHandle) {
    if let Err(e) = windows::show_settings(app) {
        eprintln!("settings: {e}");
    }
}

/// Settings file, models folder and history folder. Models are large and history is private, so
/// on Windows both stay out of the roaming profile.
fn folders(app: &tauri::App) -> tauri::Result<(PathBuf, PathBuf, PathBuf)> {
    let path = app.path();
    let settings = path.app_config_dir()?.join("settings.json");
    let models = path.app_local_data_dir()?.join("models");
    let history = path.app_local_data_dir()?.join("history");
    let old = |dir: PathBuf| dir.with_file_name(OLD_IDENTIFIER);
    move_once(&old(path.app_data_dir()?).join("models"), &models);
    move_once(
        &old(path.app_config_dir()?).join("settings.json"),
        &settings,
    );
    for dir in [path.app_data_dir()?, path.app_config_dir()?] {
        let _ = fs::remove_dir(old(dir)); // Only when nothing else is left in it.
    }
    Ok((settings, models, history))
}

fn move_once(from: &Path, to: &Path) {
    if to.exists() || !from.exists() {
        return;
    }
    let moved = to
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::rename(from, to));
    if let Err(e) = moved {
        eprintln!("could not move {} to {}: {e}", from.display(), to.display());
    }
}

/// Off the main thread, so a large history never delays the first window.
fn forget_old(history: history::Store, keep_days: u32) {
    std::thread::spawn(move || {
        if let Err(e) = history.keep_days(keep_days, history::now_ms()) {
            eprintln!("{e}");
        }
    });
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let (file, models, history_folder) = folders(app)?;
    let file = settings::SettingsFile(file);
    let secrets = Box::new(settings::Keychain(KEYCHAIN));
    let history = history::Store::new(history_folder);
    let engine = engine::Engine::new(
        Arc::new(shell::Desktop(app.handle().clone())),
        modules::registry(&models),
        file,
        secrets,
        history.clone(),
    );
    let settings = engine.settings();
    forget_old(history.clone(), settings.history.keep_days);
    app.manage(history);
    app.manage(windows::Desk::default());
    app.manage(caption::Resizes::watch(app.handle()));
    app.manage::<engine::Shared>(engine.clone());
    windows::float(app.handle());
    windows::arrange(app.handle(), &settings);
    windows::backdrop(app.handle(), settings.subtitle.backdrop);
    windows::watch_displays(app.handle());

    let toggle = MenuItem::with_id(app, "toggle", "Start / Stop", true, None::<&str>)?;
    let open = MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit OpenLang", true, None::<&str>)?;
    let line = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&toggle, &open, &line, &quit])?;
    app.manage(hotkey::TrayEntry(toggle));
    // A taken shortcut leaves everything else working; Settings offers another.
    if let Err(e) = hotkey::replace(app.handle(), None, &settings.hotkey) {
        eprintln!("hotkey: {e}");
    }
    with_icon(TrayIconBuilder::with_id("tray"), app)
        .tooltip("OpenLang")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "toggle" => commands::toggle(app),
            "settings" => open_settings(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// macOS tints the template icon to match the menu bar.
#[cfg(target_os = "macos")]
fn with_icon(tray: TrayIconBuilder<Wry>, _app: &tauri::App) -> TrayIconBuilder<Wry> {
    tray.icon(tauri::include_image!("icons/tray.png"))
        .icon_as_template(true)
}

/// Windows and Linux trays show the app icon, which stays visible on a dark or light taskbar.
#[cfg(not(target_os = "macos"))]
fn with_icon(tray: TrayIconBuilder<Wry>, app: &tauri::App) -> TrayIconBuilder<Wry> {
    let Some(icon) = app.default_window_icon() else {
        return tray;
    };
    tray.icon(icon.clone())
}

/// The floating windows live as long as the app; the caption remembers the size people give it.
fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let Some(floating) = Floating::from_label(window.label()) else {
        return;
    };
    match event {
        WindowEvent::Resized(_) if floating == Floating::Caption => {
            // None until setup has run.
            if let Some(resizes) = window.try_state::<caption::Resizes>() {
                resizes.resized();
            }
        }
        WindowEvent::CloseRequested { api, .. } => api.prevent_close(),
        _ => {}
    }
}

/// Every command the windows can invoke, named once: the windows' `Command` type is generated
/// from `COMMANDS` (`bindings.rs`).
macro_rules! commands {
    ($($module:ident :: $command:ident),* $(,)?) => {
        fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
            tauri::generate_handler![$($module::$command),*]
        }

        #[cfg(test)]
        const COMMANDS: &[&str] = &[$(stringify!($command)),*];
    };
}

commands![
    commands::snapshot,
    commands::current,
    commands::save,
    commands::set_secret,
    commands::start,
    commands::stop,
    commands::pause_download,
    commands::cancel_download,
    commands::resume_download,
    commands::show_settings,
    commands::show_history,
    history::history_sessions,
    history::history_read,
    history::history_delete,
    history::history_delete_all,
    history::history_export,
    windows::set_visible,
    windows::resize_island,
    caption::fit_caption,
    windows::drag_start,
    windows::drag_move,
    commands::drag_end,
    commands::set_preset,
    windows::preview,
    commands::open_privacy,
    commands::platform,
];

fn main() {
    // On Wayland, windows cannot place themselves or stay on top, and global shortcuts need
    // X11, so GTK runs through XWayland when it is there and the user has not chosen.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("DISPLAY").is_some()
        && std::env::var_os("GDK_BACKEND").is_none()
    {
        // SAFETY: no other thread exists yet.
        unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    }
    let shortcuts = Shortcuts::new()
        .with_handler(|app, _, event| {
            if event.state() == ShortcutState::Pressed {
                commands::toggle(app);
            }
        })
        .build();
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            open_settings(app)
        }))
        .plugin(shortcuts)
        .invoke_handler(handler())
        .on_window_event(on_window_event)
        .setup(setup)
        .build(tauri::generate_context!());
    match result {
        Ok(app) => run(app),
        Err(e) => {
            eprintln!("OpenLang could not start: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
fn run(mut app: tauri::App) {
    // Must come before any window exists: a window born in a Dock app cannot float over another
    // app's full-screen space.
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    let stopped = Arc::new(AtomicBool::new(false));
    app.run(move |app, event| {
        if stopped.load(SeqCst) {
            return;
        }
        let Some(engine) = app.try_state::<engine::Shared>() else {
            return;
        };
        match event {
            // Quitting stops the session first, off the main thread, which Apple Translation
            // needs meanwhile: its last words are kept, and no Whisper session still holds GPU
            // memory at process exit, where ggml aborts on it.
            RunEvent::ExitRequested { code, api, .. } => {
                api.prevent_exit();
                let (engine, app, stopped) = (engine.inner().clone(), app.clone(), stopped.clone());
                std::thread::spawn(move || {
                    engine.stop();
                    stopped.store(true, SeqCst);
                    app.exit(code.unwrap_or(0));
                });
            }
            // macOS quits through NSApplication's terminate: (Cmd+Q, an AppleEvent, logout)
            // without ExitRequested, and the process exits right after this event.
            RunEvent::Exit => {
                stopped.store(true, SeqCst);
                stop_before_exit(engine.inner().clone());
            }
            _ => {}
        }
    });
}

/// Stops the engine on another thread while the main run loop keeps turning, so Apple
/// Translation can still finish the last words. `Session::stop` bounds the wait.
fn stop_before_exit(engine: engine::Shared) {
    let stopping = std::thread::spawn(move || engine.stop());
    #[cfg(target_os = "macos")]
    while !stopping.is_finished() {
        turn_run_loop(0.01);
    }
    let _ = stopping.join();
}

/// Runs the main thread's run loop for at most `seconds`.
#[cfg(target_os = "macos")]
fn turn_run_loop(seconds: f64) {
    use std::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: u8) -> i32;
    }
    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 1) };
}
