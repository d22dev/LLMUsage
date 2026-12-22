//! The tray icon doubles as a gauge: a ring that fills with the limit closest to running out.

use tauri::{
    AppHandle, Manager, PhysicalPosition, Rect, WebviewWindow,
    image::Image,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

use crate::{ProviderView, alerts, worker};

const ID: &str = "main";
const SIZE: u32 = 32;

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open LLM Usage", true, None::<&str>)?;
    let refresh = MenuItem::with_id(app, "refresh", "Refresh now", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    TrayIconBuilder::with_id(ID)
        .icon(gauge(None))
        .tooltip("LLM Usage")
        .menu(&Menu::with_items(app, &[&open, &refresh, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show(app, None),
            "refresh" => worker::refresh_now(app),
            "quit" => app.exit(0),
            _ => {}
        })
        // Linux sends no click events, so there the menu's Open item is the way in.
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                toggle(tray.app_handle(), rect);
            }
        })
        .build(app)?;
    Ok(())
}

fn toggle(app: &AppHandle, icon: Rect) {
    let state = app.state::<crate::AppState>();
    // Clicking the icon takes focus from an open panel first, which hides it. That same click
    // must not open it again.
    let just_hidden = state
        .hidden_at
        .lock()
        .unwrap()
        .is_some_and(|at| at.elapsed().as_millis() < 300);
    if !just_hidden {
        show(app, Some(icon));
    }
}

/// Opens the panel next to the tray icon, or in the corner of the screen when its place is unknown.
pub fn show(app: &AppHandle, icon: Option<Rect>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Some(position) = position(&window, icon) {
        let _ = window.set_position(position);
    }
    let _ = window.show();
    let _ = window.set_focus();
}

fn position(window: &WebviewWindow, icon: Option<Rect>) -> Option<PhysicalPosition<i32>> {
    let icon = icon.map(|rect| {
        let (at, size) = (rect.position.to_physical::<f64>(1.0), rect.size.to_physical::<f64>(1.0));
        (at.x + size.width / 2.0, at.y + size.height / 2.0)
    });
    let monitor = icon
        .and_then(|(x, y)| window.monitor_from_point(x, y).ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let size = window.outer_size().ok()?;
    let area = monitor.work_area();
    let margin = (8.0 * monitor.scale_factor()) as i32;
    let (left, top) = (area.position.x + margin, area.position.y + margin);
    let right = area.position.x + area.size.width as i32 - size.width as i32 - margin;
    let bottom = area.position.y + area.size.height as i32 - size.height as i32 - margin;
    let middle = f64::from(area.position.y) + f64::from(area.size.height) / 2.0;
    let (x, y) = match icon {
        Some((x, y)) => (x as i32 - size.width as i32 / 2, if y < middle { top } else { bottom }),
        None => (right, bottom),
    };
    Some(PhysicalPosition::new(x.clamp(left, right.max(left)), y.clamp(top, bottom.max(top))))
}

pub fn update(app: &AppHandle, providers: &[ProviderView]) {
    let Some(tray) = app.tray_by_id(ID) else {
        return;
    };
    let _ = tray.set_icon(Some(gauge(worst(providers))));
    let _ = tray.set_tooltip(Some(tooltip(providers)));
}

fn worst(providers: &[ProviderView]) -> Option<f64> {
    providers
        .iter()
        .flat_map(|p| p.reading.iter().flat_map(|r| &r.limits))
        .map(|limit| limit.used_percent)
        .reduce(f64::max)
}

fn tooltip(providers: &[ProviderView]) -> String {
    let mut text = "LLM Usage".to_owned();
    for provider in providers {
        let Some(limit) = provider
            .reading
            .iter()
            .flat_map(|r| &r.limits)
            .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
        else {
            continue;
        };
        let line = format!("\n{}: {:.0}% of {}", provider.name, limit.used_percent, limit.name.to_lowercase());
        // Windows cuts tooltips off at 127 characters.
        if text.chars().count() + line.chars().count() > 127 {
            break;
        }
        text += &line;
    }
    text
}

fn gauge(used_percent: Option<f64>) -> Image<'static> {
    let used = used_percent.unwrap_or(0.0).clamp(0.0, 100.0);
    let fill = match 100.0 - used {
        left if left <= alerts::CRITICAL_LEFT => [0xdc, 0x3c, 0x3d],
        left if left <= alerts::WARNING_LEFT => [0xfb, 0xb3, 0x15],
        _ => [0x33, 0x8c, 0xed],
    };
    let center = f64::from(SIZE) / 2.0;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (dx, dy) = (f64::from(x) + 0.5 - center, f64::from(y) + 0.5 - center);
            let distance = dx.hypot(dy);
            // Clockwise from the top, as a share of the full turn.
            let turn = (dx.atan2(-dy) / std::f64::consts::TAU).rem_euclid(1.0);
            let coverage = (15.0 - distance).clamp(0.0, 1.0) * (distance - 8.0).clamp(0.0, 1.0);
            let color = if turn * 100.0 < used { fill } else { [0x8c, 0x8c, 0x8c] };
            rgba.extend(color);
            rgba.push((coverage * 255.0) as u8);
        }
    }
    Image::new_owned(rgba, SIZE, SIZE)
}
