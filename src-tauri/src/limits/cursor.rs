//! Cursor reports plan usage only online; the desktop app keeps the sign-in in its state database.

use chrono::Utc;
use serde_json::{Value, json as object};

use super::{Check, Extra, Failure, Limit, Reading, agent, expired, json, jwt_expired, number, title_case, unreadable};
use crate::history::open_read_only;

const APP: &str = "Cursor";

pub fn check() -> Option<Check> {
    let state = dirs::config_dir()?.join("Cursor/User/globalStorage/state.vscdb");
    let conn = open_read_only(&state).ok()?;
    let value = |key: &str| {
        conn.query_row("SELECT value FROM ItemTable WHERE key = ?1", [key], |r| r.get::<_, String>(0))
            .ok()
            .filter(|text| !text.is_empty())
    };
    let token = value("cursorAuth/accessToken")?;
    let plan = value("cursorAuth/stripeMembershipType").map(|p| title_case(&p));
    Some(Check { live: fetch(&token, plan), logged: None, account: None })
}

fn fetch(token: &str, plan: Option<String>) -> Result<Reading, Failure> {
    let now = Utc::now().timestamp_millis();
    if jwt_expired(token, now) {
        return Err(expired(APP));
    }
    let response = agent()
        .post("https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage")
        .header("Authorization", format!("Bearer {token}"))
        .header("Connect-Protocol-Version", "1")
        .send_json(object!({}));
    let mut reading = map(&json(APP, response)?, now).ok_or_else(|| unreadable(APP))?;
    reading.plan = plan;
    Ok(reading)
}

fn map(body: &Value, now: i64) -> Option<Reading> {
    let time = |field: &str| number(&body[field]).map(|ms| ms as i64);
    let (start, end) = (time("billingCycleStart"), time("billingCycleEnd"));
    let window_ms = end.zip(start).map(|(end, start)| end - start);
    let plan = &body["planUsage"];
    let total = number(&plan["totalPercentUsed"]).or_else(|| {
        let limit = number(&plan["limit"]).filter(|limit| *limit > 0.0)?;
        Some((limit - number(&plan["remaining"])?) / limit * 100.0)
    });
    let limits: Vec<_> = [
        ("Total usage", total),
        ("Auto", number(&plan["autoPercentUsed"])),
        ("API models", number(&plan["apiPercentUsed"])),
    ]
    .into_iter()
    .filter_map(|(name, used)| {
        Some(Limit { name: name.into(), used_percent: used?, resets_at: end, window_ms })
    })
    .collect();
    let spend = &body["spendLimitUsage"];
    let extras = [("individualUsed", "individualLimit"), ("pooledUsed", "pooledLimit")]
        .into_iter()
        .find_map(|(used, limit)| {
            let limit = number(&spend[limit]).filter(|cents| *cents > 0.0)?;
            let used = number(&spend[used]).unwrap_or(0.0);
            Some(Extra {
                name: "On-demand".into(),
                value: format!("${:.2} of ${:.2}", used / 100.0, limit / 100.0),
            })
        })
        .into_iter()
        .collect();
    (!limits.is_empty()).then_some(Reading { limits, extras, read_at: now, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_the_billing_cycle() {
        let body = object!({
            "billingCycleStart": "1768399334000", "billingCycleEnd": "1771077734000",
            "planUsage": {"limit": 40000, "remaining": 30000, "apiPercentUsed": 46.4},
            "spendLimitUsage": {"individualLimit": 10000, "individualUsed": 250}
        });
        let reading = map(&body, 1).unwrap();
        assert_eq!(reading.limits[0].used_percent, 25.0);
        assert_eq!(reading.limits[1].name, "API models");
        assert_eq!(reading.limits[0].resets_at, Some(1_771_077_734_000));
        assert_eq!(reading.extras[0].value, "$2.50 of $100.00");
    }
}
