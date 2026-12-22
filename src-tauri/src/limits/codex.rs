//! Codex's limits cover the ChatGPT account across the CLI, the desktop app, and IDEs.

use chrono::Utc;
use serde_json::Value;

use super::{Check, Extra, Failure, Limit, Reading, agent, expired, json, jwt_expired, number, title_case, unreadable, window_name};
use crate::paths;

const APP: &str = "Codex";

pub fn check(logged: Option<(i64, Value)>) -> Option<Check> {
    let tokens = paths::codex_homes().into_iter().find_map(|home| {
        let text = std::fs::read_to_string(home.join("auth.json")).ok()?;
        let tokens = serde_json::from_str::<Value>(&text).ok()?["tokens"].take();
        tokens["access_token"].is_string().then_some(tokens)
    });
    // An API key has no plan limits, and old logged ones no longer apply without a sign-in.
    let tokens = tokens?;
    Some(Check { live: fetch(&tokens), logged: logged.and_then(|(at, limits)| map_logged(at, &limits)) })
}

fn fetch(tokens: &Value) -> Result<Reading, Failure> {
    let now = Utc::now().timestamp_millis();
    let token = tokens["access_token"].as_str().unwrap_or_default();
    if jwt_expired(token, now) {
        return Err(expired(APP));
    }
    let mut request = agent()
        .get("https://chatgpt.com/backend-api/wham/usage")
        .header("Authorization", format!("Bearer {token}"));
    if let Some(account) = tokens["account_id"].as_str() {
        request = request.header("ChatGPT-Account-Id", account);
    }
    map(&json(APP, request.call())?, now).ok_or_else(|| unreadable(APP))
}

fn map(body: &Value, now: i64) -> Option<Reading> {
    let mut limits = windows(&body["rate_limit"], "");
    for extra in body["additional_rate_limits"].as_array().into_iter().flatten() {
        let name = extra["limit_name"].as_str().unwrap_or("Other");
        limits.extend(windows(&extra["rate_limit"], name));
    }
    let mut extras = Vec::new();
    let credits = &body["credits"];
    if credits["has_credits"] == true
        && let Some(balance) = number(&credits["balance"])
    {
        extras.push(Extra { name: "Credits".into(), value: format!("{balance:.0} left") });
    }
    if let Some(resets) = body["rate_limit_reset_credits"]["available_count"].as_i64()
        && resets > 0
    {
        extras.push(Extra { name: "Limit resets".into(), value: format!("{resets} available") });
    }
    let plan = body["plan_type"].as_str().map(title_case);
    (plan.is_some() || !limits.is_empty())
        .then_some(Reading { plan, limits, extras, read_at: now, problem: None })
}

fn windows(rate_limit: &Value, prefix: &str) -> Vec<Limit> {
    ["primary_window", "secondary_window"]
        .into_iter()
        .filter_map(|slot| {
            let window = &rate_limit[slot];
            limit(prefix, window, number(&window["limit_window_seconds"])? * 1000.0, &window["reset_at"])
        })
        .collect()
}

fn map_logged(read_at: i64, rate_limits: &Value) -> Option<Reading> {
    let limits: Vec<_> = ["primary", "secondary"]
        .into_iter()
        .filter_map(|slot| {
            let window = &rate_limits[slot];
            limit("", window, number(&window["window_minutes"])? * 60_000.0, &window["resets_at"])
        })
        .collect();
    (!limits.is_empty()).then_some(Reading { limits, read_at, ..Default::default() })
}

fn limit(prefix: &str, window: &Value, window_ms: f64, resets_at: &Value) -> Option<Limit> {
    let name = window_name(window_ms as i64);
    Some(Limit {
        name: if prefix.is_empty() { name } else { format!("{prefix} {}", name.to_lowercase()) },
        used_percent: number(&window["used_percent"])?,
        resets_at: number(resets_at).map(|seconds| (seconds * 1000.0) as i64),
        window_ms: Some(window_ms as i64),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn maps_live_usage() {
        let body = json!({
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {"used_percent": 1, "limit_window_seconds": 18000, "reset_at": 1797909683},
                "secondary_window": {"used_percent": 46, "limit_window_seconds": 604800, "reset_at": 1798334252}
            },
            "additional_rate_limits": [{"limit_name": "Spark", "rate_limit": {
                "primary_window": {"used_percent": 5, "limit_window_seconds": 18000, "reset_at": 1}}}],
            "credits": {"has_credits": true, "balance": "120"},
            "rate_limit_reset_credits": {"available_count": 2}
        });
        let reading = map(&body, 1).unwrap();
        let names: Vec<_> = reading.limits.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Session", "Weekly", "Spark session"]);
        assert_eq!(reading.limits[1].resets_at, Some(1_798_334_252_000));
        assert_eq!(reading.extras.len(), 2);
    }

    #[test]
    fn maps_limits_logged_in_a_session() {
        let logged = json!({"primary": {"used_percent": 1.0, "window_minutes": 300, "resets_at": 5}, "secondary": null});
        let reading = map_logged(7, &logged).unwrap();
        assert_eq!((reading.read_at, reading.limits.len()), (7, 1));
        assert_eq!(reading.limits[0].name, "Session");
    }
}
