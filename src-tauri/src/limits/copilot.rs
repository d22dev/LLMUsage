//! GitHub Copilot's monthly allowances, read with the sign-in its editor plugins or `gh` keep.

use std::process::{Command, Stdio};

use chrono::Utc;
use serde_json::Value;

use super::{Check, Extra, Failure, HOUR_MS, Limit, Reading, agent, json, number, parse_time, title_case, unreadable};
use crate::paths;

const APP: &str = "GitHub Copilot";

pub fn check() -> Option<Check> {
    let token = plugin_token().or_else(cli_token)?;
    Some(Check { live: fetch(&token), logged: None })
}

/// `apps.json` maps "github.com:<app id>" to a sign-in; the older `hosts.json` maps "github.com".
fn plugin_token() -> Option<String> {
    let base = if cfg!(windows) { dirs::data_local_dir()? } else { paths::home().join(".config") };
    ["apps.json", "hosts.json"].into_iter().find_map(|file| {
        let text = std::fs::read_to_string(base.join("github-copilot").join(file)).ok()?;
        let hosts: serde_json::Map<String, Value> = serde_json::from_str(&text).ok()?;
        hosts
            .iter()
            .filter(|(host, _)| *host == "github.com" || host.starts_with("github.com:"))
            .find_map(|(_, entry)| entry["oauth_token"].as_str().map(str::to_owned))
    })
}

fn cli_token() -> Option<String> {
    let mut command = Command::new("gh");
    command
        .args(["auth", "token", "--hostname", "github.com"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.output().ok().filter(|o| o.status.success())?;
    let token = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!token.is_empty()).then_some(token)
}

fn fetch(token: &str) -> Result<Reading, Failure> {
    let response = agent()
        .get("https://api.github.com/copilot_internal/user")
        .header("Authorization", format!("token {token}"))
        .header("Accept", "application/json")
        .header("X-Github-Api-Version", "2025-04-01")
        .call();
    map(&json(APP, response)?, Utc::now().timestamp_millis()).ok_or_else(|| unreadable(APP))
}

fn map(body: &Value, now: i64) -> Option<Reading> {
    let resets_at = ["quota_reset_date", "limited_user_reset_date"].into_iter().find_map(|field| {
        parse_time(&body[field]).or_else(|| {
            let day: chrono::NaiveDate = body[field].as_str()?.parse().ok()?;
            Some(day.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
        })
    });
    let limit = |name: &str, used_percent: f64| Limit {
        name: name.into(),
        used_percent,
        resets_at,
        window_ms: Some(30 * 24 * HOUR_MS),
    };
    let quotas = &body["quota_snapshots"];
    let mut limits: Vec<_> = [
        ("Premium requests", "premium_interactions"),
        ("Chat", "chat"),
        ("Completions", "completions"),
    ]
    .into_iter()
    .filter_map(|(name, field)| {
        let quota = &quotas[field];
        let entitlement = number(&quota["entitlement"]);
        if quota["unlimited"] == true || entitlement.is_some_and(|e| e <= 0.0) {
            return None;
        }
        let left = number(&quota["percent_remaining"])
            .or_else(|| Some(number(&quota["remaining"])? / entitlement? * 100.0))?;
        Some(limit(name, 100.0 - left))
    })
    .collect();
    if limits.is_empty() {
        // The free plan counts what is left instead.
        limits.extend([("Chat", "chat"), ("Completions", "completions")].into_iter().filter_map(|(name, field)| {
            let total = number(&body["monthly_quotas"][field]).filter(|total| *total > 0.0)?;
            let left = number(&body["limited_user_quotas"][field])?;
            Some(limit(name, (total - left) / total * 100.0))
        }));
    }
    let premium = &quotas["premium_interactions"];
    let overage = number(&premium["overage_count"]).filter(|n| *n > 0.0);
    let extras = overage
        .map(|n| Extra { name: "Extra requests".into(), value: format!("{n:.0}") })
        .into_iter()
        .collect();
    let plan = body["copilot_plan"].as_str().map(title_case);
    (plan.is_some() || !limits.is_empty())
        .then_some(Reading { plan, limits, extras, read_at: now, problem: None })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn maps_paid_and_free_plans() {
        let paid = json!({"copilot_plan": "pro", "quota_reset_date": "2027-01-01", "quota_snapshots": {
            "premium_interactions": {"percent_remaining": 80, "entitlement": 300},
            "chat": {"unlimited": true, "entitlement": -1}}});
        let reading = map(&paid, 1).unwrap();
        assert_eq!(reading.limits.len(), 1);
        assert_eq!(reading.limits[0].used_percent, 20.0);
        assert_eq!(reading.limits[0].resets_at, Some(1_798_761_600_000));

        let free = json!({"limited_user_quotas": {"chat": 410}, "monthly_quotas": {"chat": 500}});
        assert_eq!(map(&free, 1).unwrap().limits[0].used_percent, 18.0);
    }
}
