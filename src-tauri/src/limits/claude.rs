//! Claude's limits cover the whole account: Claude Code, the desktop app, Cowork, and claude.ai.

use chrono::Utc;
use serde_json::Value;

use super::{Check, Extra, Failure, Limit, Reading, SESSION_MS, WEEK_MS, agent, expired, json, number, parse_time, title_case, unreadable};
use crate::paths;

const APP: &str = "Claude Code";

pub fn check() -> Option<Check> {
    let credentials = paths::claude_config_dirs().into_iter().find_map(|dir| {
        let text = std::fs::read_to_string(dir.join(".credentials.json")).ok()?;
        let oauth = serde_json::from_str::<Value>(&text).ok()?["claudeAiOauth"].take();
        oauth["accessToken"].is_string().then_some(oauth)
    });
    let logged = desktop_reading();
    let live = match credentials {
        Some(oauth) => fetch(&oauth),
        None if logged.is_some() => Err(Failure::new(
            "Read from Claude Desktop. Sign in to Claude Code to see live limits and reset times.",
        )),
        None => return None,
    };
    Some(Check { live, logged, account: None })
}

fn fetch(oauth: &Value) -> Result<Reading, Failure> {
    let now = Utc::now().timestamp_millis();
    if oauth["expiresAt"].as_i64().is_some_and(|at| at <= now) {
        return Err(expired(APP));
    }
    let token = oauth["accessToken"].as_str().unwrap_or_default();
    let body = json(
        APP,
        agent()
            .get("https://api.anthropic.com/api/oauth/usage")
            .header("Authorization", format!("Bearer {token}"))
            .header("anthropic-beta", "oauth-2025-04-20")
            .call(),
    )?;
    let mut reading = map(&body, now).ok_or_else(|| unreadable(APP))?;
    reading.plan = plan(oauth);
    Ok(reading)
}

fn plan(oauth: &Value) -> Option<String> {
    let name = title_case(oauth["subscriptionType"].as_str()?);
    // The tier ends in the multiplier, as in "default_claude_max_20x".
    let multiplier = oauth["rateLimitTier"]
        .as_str()
        .and_then(|tier| tier.rsplit('_').next())
        .filter(|last| last.ends_with('x') && last.starts_with(|c: char| c.is_ascii_digit()));
    Some(multiplier.map_or(name.clone(), |m| format!("{name} {m}")))
}

fn map(body: &Value, now: i64) -> Option<Reading> {
    let mut limits = Vec::new();
    for (field, name, window_ms) in [
        ("five_hour", "Session", SESSION_MS),
        ("seven_day", "Weekly", WEEK_MS),
        ("seven_day_sonnet", "Sonnet weekly", WEEK_MS),
        ("seven_day_opus", "Opus weekly", WEEK_MS),
    ] {
        if let Some(used_percent) = number(&body[field]["utilization"]) {
            let resets_at = parse_time(&body[field]["resets_at"]);
            limits.push(Limit { name: name.into(), used_percent, resets_at, window_ms: Some(window_ms) });
        }
    }
    // Weekly limits for a single model arrive here, named by the model.
    for entry in body["limits"].as_array().into_iter().flatten() {
        if entry["kind"] == "weekly_scoped"
            && let Some(model) = entry["scope"]["model"]["display_name"].as_str()
            && let Some(used_percent) = number(&entry["percent"])
        {
            let name = format!("{model} weekly");
            if limits.iter().all(|l| l.name != name) {
                let resets_at = parse_time(&entry["resets_at"]);
                limits.push(Limit { name, used_percent, resets_at, window_ms: Some(WEEK_MS) });
            }
        }
    }
    let extra = &body["extra_usage"];
    let mut extras = Vec::new();
    if extra["is_enabled"] == true {
        let minor = 10f64.powf(number(&extra["decimal_places"]).unwrap_or(2.0));
        let currency = extra["currency"].as_str().unwrap_or("USD");
        let used = number(&extra["used_credits"]).unwrap_or(0.0) / minor;
        let value = match number(&extra["monthly_limit"]) {
            Some(cap) if cap > 0.0 => format!("{used:.2} of {:.2} {currency}", cap / minor),
            _ => format!("{used:.2} {currency}"),
        };
        extras.push(Extra { name: "Extra usage".into(), value });
    }
    (!limits.is_empty() || !extras.is_empty())
        .then(|| Reading { limits, extras, read_at: now, ..Default::default() })
}

/// The desktop app samples its own limits, which covers people who never use the CLI.
fn desktop_reading() -> Option<Reading> {
    paths::claude_desktop_dirs()
        .into_iter()
        .filter_map(|dir| {
            let text = std::fs::read_to_string(dir.join("plan-usage-history.json")).ok()?;
            map_desktop(&serde_json::from_str(&text).ok()?)
        })
        .max_by_key(|reading| reading.read_at)
}

fn map_desktop(history: &Value) -> Option<Reading> {
    let sample = history["samples"].as_array()?.last()?;
    let limits: Vec<_> = [("fh", "Session", SESSION_MS), ("sd", "Weekly", WEEK_MS)]
        .into_iter()
        .filter_map(|(field, name, window_ms)| {
            Some(Limit {
                name: name.into(),
                used_percent: number(&sample["u"][field])?,
                resets_at: None,
                window_ms: Some(window_ms),
            })
        })
        .collect();
    (!limits.is_empty()).then_some(Reading { limits, read_at: sample["t"].as_i64()?, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn maps_windows_model_limits_and_extra_usage() {
        let body = json!({
            "five_hour": {"utilization": 23.0, "resets_at": "2026-12-22T05:00:00Z"},
            "seven_day": {"utilization": 43, "resets_at": null},
            "seven_day_sonnet": null,
            "limits": [{"kind": "weekly_scoped", "percent": 12, "scope": {"model": {"display_name": "Fable"}}}],
            "extra_usage": {"is_enabled": true, "used_credits": 1250, "monthly_limit": 5000, "currency": "USD"}
        });
        let reading = map(&body, 1).unwrap();
        let names: Vec<_> = reading.limits.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Session", "Weekly", "Fable weekly"]);
        assert_eq!(reading.limits[0].resets_at, Some(1_797_915_600_000));
        assert_eq!(reading.extras[0].value, "12.50 of 50.00 USD");
        assert_eq!(map(&json!({"error": "x"}), 1), None);
    }

    #[test]
    fn names_the_plan_with_its_multiplier() {
        let oauth = json!({"subscriptionType": "max", "rateLimitTier": "default_claude_max_20x"});
        assert_eq!(plan(&oauth).as_deref(), Some("Max 20x"));
        let oauth = json!({"subscriptionType": "pro", "rateLimitTier": "default_claude_ai"});
        assert_eq!(plan(&oauth).as_deref(), Some("Pro"));
    }

    #[test]
    fn reads_the_desktop_apps_last_sample() {
        let history = json!({"version": 2, "samples": [
            {"t": 1, "u": {"fh": 0, "sd": 17}}, {"t": 2, "u": {"fh": 23, "sd": 43}}]});
        let reading = map_desktop(&history).unwrap();
        assert_eq!((reading.read_at, reading.limits[1].used_percent), (2, 43.0));
    }
}
