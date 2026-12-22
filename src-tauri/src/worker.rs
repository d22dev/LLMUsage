//! The background thread that owns the database: it reads logs every minute and limits every five.

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use anyhow::Result;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::{
    AppState, PROVIDERS, ProviderView, Settings, Snapshot, alerts, history,
    limits::{self, Reading},
    store::Store,
    tray,
};

const LOGS_EVERY: Duration = Duration::from_secs(60);
const LIMITS_EVERY: Duration = Duration::from_secs(5 * 60);

pub enum Command {
    Refresh,
    SetSettings(Settings),
}

pub fn refresh_now(app: &AppHandle) {
    let _ = app.state::<AppState>().commands.lock().unwrap().send(Command::Refresh);
}

pub fn run(app: AppHandle, mut store: Store, commands: Receiver<Command>) {
    let mut backoff = limits::Backoff::default();
    let mut limits_read: Option<Instant> = None;
    // Show the last known values at once; the first read can take a few seconds.
    publish(&app, &store, Vec::new());
    loop {
        let mut problems = history::collect(&mut store);
        if limits_read.is_none_or(|at| at.elapsed() >= LIMITS_EVERY) {
            // New usage should not wait for the network.
            publish(&app, &store, problems.clone());
            if let Err(error) = limits::refresh(&store, &mut backoff) {
                problems.push(format!("Limits: {error:#}"));
            }
            limits_read = Some(Instant::now());
            notify(&app, &store);
        }
        publish(&app, &store, problems);
        match commands.recv_timeout(LOGS_EVERY) {
            Ok(Command::Refresh) => limits_read = None,
            Ok(Command::SetSettings(settings)) => {
                let _ = store.set("settings", &settings);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn readings(store: &Store) -> Vec<ProviderView> {
    PROVIDERS
        .iter()
        .map(|(id, name)| ProviderView {
            id,
            name,
            reading: store.get::<Option<Reading>>(&limits::key(id)).flatten(),
        })
        .collect()
}

fn publish(app: &AppHandle, store: &Store, mut problems: Vec<String>) {
    let usage = store.usage().unwrap_or_else(|error| {
        problems.push(format!("Usage history: {error:#}"));
        Vec::new()
    });
    let snapshot = Snapshot {
        providers: readings(store),
        usage,
        today: chrono::Local::now().format("%Y-%m-%d").to_string(),
        updated_at: chrono::Utc::now().timestamp_millis(),
        problems,
        settings: store.get("settings").unwrap_or_default(),
    };
    tray::update(app, &snapshot.providers);
    let _ = app.emit("snapshot", &snapshot);
    *app.state::<AppState>().snapshot.lock().unwrap() = snapshot;
}

fn notify(app: &AppHandle, store: &Store) {
    let mut notified: alerts::Notified = store.get("notified").unwrap_or_default();
    let mut messages = Vec::new();
    for provider in readings(store) {
        // An old reading says nothing about where the limit is now.
        let Some(reading) = provider.reading.filter(|r| r.problem.is_none()) else {
            continue;
        };
        messages.extend(
            reading
                .limits
                .iter()
                .filter_map(|limit| alerts::check(&mut notified, provider.id, provider.name, limit)),
        );
    }
    let saved: Result<()> = store.set("notified", &notified);
    let settings: Settings = store.get("settings").unwrap_or_default();
    if saved.is_ok() && settings.alerts && !messages.is_empty() {
        let _ = app
            .notification()
            .builder()
            .title("Running low")
            .body(messages.join("\n"))
            .show();
    }
}
