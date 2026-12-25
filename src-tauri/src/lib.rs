//! LLM Usage: a tray app that tracks AI agents' plan limits and token usage on this computer.

mod alerts;
pub mod history;
pub mod limits;
mod paths;
pub mod store;
mod tray;
mod worker;

use std::{
    io::{ErrorKind, Write},
    sync::{
        Mutex, Once,
        atomic::AtomicBool,
        mpsc::{Sender, channel},
    },
    time::Instant,
};

use serde::{Deserialize, Serialize};
use tauri::{Manager, State, WindowEvent, webview::PageLoadEvent};
use tauri_plugin_autostart::ManagerExt;

use limits::Reading;
use store::{ActiveDay, Store, UsageRow};
use worker::Command;

/// Passed at login, when the app should start without opening its panel.
const HIDDEN_FLAG: &str = "--hidden";

pub const PROVIDERS: [(&str, &str); 7] = [
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("gemini", "Gemini CLI"),
    ("cursor", "Cursor"),
    ("copilot", "GitHub Copilot"),
    ("opencode", "OpenCode"),
];

#[derive(Clone, Serialize)]
pub struct ProviderView {
    pub id: &'static str,
    pub name: &'static str,
    pub reading: Option<Reading>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub alerts: bool,
    /// Show how much of a limit is left instead of how much is used.
    pub show_left: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { alerts: true, show_left: false }
    }
}

/// Everything the panel shows.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    providers: Vec<ProviderView>,
    usage: Vec<UsageRow>,
    /// `None` when it couldn't be worked out, which is not the same as no time at all.
    active_time: Option<Vec<ActiveDay>>,
    today: String,
    updated_at: i64,
    problems: Vec<String>,
    settings: Settings,
    /// Whether limits are being read, or a refresh was asked for and has not started yet.
    refreshing: bool,
}

pub struct AppState {
    snapshot: Mutex<Snapshot>,
    commands: Mutex<Sender<Command>>,
    refresh_asked: AtomicBool,
    hidden_at: Mutex<Option<Instant>>,
}

#[tauri::command]
fn snapshot(state: State<AppState>) -> Snapshot {
    state.snapshot.lock().unwrap().clone()
}

#[tauri::command]
fn refresh(app: tauri::AppHandle) {
    worker::refresh_now(&app);
}

#[tauri::command]
fn set_settings(state: State<AppState>, settings: Settings) {
    let _ = state.commands.lock().unwrap().send(Command::SetSettings(settings));
}

#[tauri::command]
fn autostart(app: tauri::AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let autostart = app.autolaunch();
    let result = if enabled { autostart.enable() } else { autostart.disable() };
    result.map_err(|e| e.to_string())
}

/// Saves a picture to Downloads under a name not taken yet, and returns that name.
#[tauri::command]
fn save_image(app: tauri::AppHandle, png: Vec<u8>) -> Result<String, String> {
    let folder = app.path().download_dir().map_err(|e| e.to_string())?;
    let day = chrono::Local::now().format("%Y-%m-%d");
    for copy in 1.. {
        let suffix = if copy == 1 { String::new() } else { format!(" ({copy})") };
        let name = format!("LLM Usage {day}{suffix}.png");
        match std::fs::File::create_new(folder.join(&name)) {
            Ok(mut file) => return file.write_all(&png).map(|()| name).map_err(|e| e.to_string()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    unreachable!("some name is always free")
}

#[tauri::command]
fn hide(window: tauri::WebviewWindow) {
    let _ = window.hide();
}

pub fn run() {
    let (commands, receiver) = channel();
    let first_load = Once::new();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| tray::show(app, None)))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![HIDDEN_FLAG]),
        ))
        .plugin(tauri_plugin_notification::init())
        .manage(AppState {
            snapshot: Mutex::default(),
            commands: Mutex::new(commands),
            refresh_asked: AtomicBool::default(),
            hidden_at: Mutex::default(),
        })
        .invoke_handler(tauri::generate_handler![
            snapshot, refresh, set_settings, autostart, set_autostart, save_image, hide
        ])
        .on_window_event(|window, event| match event {
            WindowEvent::Focused(false) => {
                *window.state::<AppState>().hidden_at.lock().unwrap() = Some(Instant::now());
                let _ = window.hide();
            }
            // Closing the panel leaves the app in the tray; Quit is in the tray menu.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            _ => {}
        })
        // Shown any earlier, the panel loses focus to its own page as that starts, and hides again.
        .on_page_load(move |webview, page| {
            if page.event() == PageLoadEvent::Finished && !std::env::args().any(|arg| arg == HIDDEN_FLAG) {
                first_load.call_once(|| tray::show(webview.app_handle(), None));
            }
        })
        .setup(|app| {
            let store = Store::open(&app.path().app_data_dir()?.join("usage.db"))?;
            tray::create(app.handle())?;
            let handle = app.handle().clone();
            std::thread::spawn(move || worker::run(handle, store, receiver));
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("LLM Usage could not start");
}
