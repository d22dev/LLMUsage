//! The background thread that owns the database: it reads logs every minute and limits every five.

use std::{
    sync::{
        atomic::Ordering,
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::{
    AppState, PROVIDERS, ProviderView, Settings, Snapshot, alerts, history,
    limits::{self, Reading},
    store::{ActiveDay, Store, UsageRow},
    tray,
};

const LOGS_EVERY: Duration = Duration::from_secs(60);
const LIMITS_EVERY: Duration = Duration::from_secs(5 * 60);

pub enum Command {
    Refresh,
    SetSettings(Settings),
}

pub fn refresh_now(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.refresh_asked.store(true, Ordering::Relaxed);
    let _ = state.commands.lock().unwrap().send(Command::Refresh);
}

/// What the panel shows. Each part is read again only when what it comes from changes.
struct View {
    usage: Vec<UsageRow>,
    active_time: Option<Vec<ActiveDay>>,
    history_problems: Vec<String>,
    providers: Vec<ProviderView>,
    limits_problem: Option<String>,
    settings: Settings,
    reading_limits: bool,
}

impl View {
    fn read_history(&mut self, store: &Store, mut problems: Vec<String>) {
        self.usage = store.usage().unwrap_or_else(|error| {
            problems.push(format!("Usage history: {error:#}"));
            Vec::new()
        });
        self.active_time = store
            .active_time()
            .inspect_err(|error| problems.push(format!("Active time: {error:#}")))
            .ok();
        self.history_problems = problems;
    }

    fn publish(&self, app: &AppHandle) {
        let state = app.state::<AppState>();
        let snapshot = Snapshot {
            providers: self.providers.clone(),
            usage: self.usage.clone(),
            active_time: self.active_time.clone(),
            today: chrono::Local::now().format("%Y-%m-%d").to_string(),
            updated_at: chrono::Utc::now().timestamp_millis(),
            problems: self.history_problems.iter().chain(&self.limits_problem).cloned().collect(),
            settings: self.settings.clone(),
            refreshing: self.reading_limits || state.refresh_asked.load(Ordering::Relaxed),
        };
        tray::update(app, &snapshot.providers);
        let _ = app.emit("snapshot", &snapshot);
        *state.snapshot.lock().unwrap() = snapshot;
    }
}

pub fn run(app: AppHandle, mut store: Store, commands: Receiver<Command>) {
    let mut backoff = limits::Backoff::default();
    let mut view = View {
        usage: Vec::new(),
        active_time: None,
        history_problems: Vec::new(),
        providers: readings(&store),
        limits_problem: None,
        settings: store.get("settings").unwrap_or_default(),
        reading_limits: true,
    };
    // Show the last known values at once; the first read can take a few seconds.
    view.read_history(&store, Vec::new());
    view.publish(&app);
    let mut logs_due = Instant::now();
    let mut limits_due = Instant::now();
    loop {
        if Instant::now() >= logs_due {
            let problems = history::collect(&mut store);
            view.read_history(&store, problems);
            logs_due = Instant::now() + LOGS_EVERY;
        }
        if Instant::now() >= limits_due {
            app.state::<AppState>().refresh_asked.store(false, Ordering::Relaxed);
            view.reading_limits = true;
            view.publish(&app); // New usage should not wait for the network.
            view.limits_problem = limits::refresh(&store, &mut backoff).err().map(|error| format!("Limits: {error:#}"));
            view.providers = readings(&store);
            view.reading_limits = false;
            limits_due = Instant::now() + LIMITS_EVERY;
            notify(&app, &store, &view);
        }
        view.publish(&app);
        match commands.recv_timeout(logs_due.saturating_duration_since(Instant::now())) {
            Ok(Command::Refresh) => (logs_due, limits_due) = (Instant::now(), Instant::now()),
            Ok(Command::SetSettings(settings)) => {
                let _ = store.set("settings", &settings);
                view.settings = settings;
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

fn notify(app: &AppHandle, store: &Store, view: &View) {
    let mut notified: alerts::Notified = store.get("notified").unwrap_or_default();
    let mut messages = Vec::new();
    for provider in &view.providers {
        // An old reading says nothing about where the limit is now.
        let Some(reading) = provider.reading.as_ref().filter(|r| r.problem.is_none()) else {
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
    if saved.is_ok() && view.settings.alerts && !messages.is_empty() {
        let _ = app
            .notification()
            .builder()
            .title("Running low")
            .body(messages.join("\n"))
            .show();
    }
}
