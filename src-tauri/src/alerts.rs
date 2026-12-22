//! Decides when a limit has run low enough to notify about, once per level until it recovers.

use std::collections::HashMap;

use crate::limits::Limit;

pub const WARNING_LEFT: f64 = 30.0;
pub const CRITICAL_LEFT: f64 = 10.0;

/// The level already notified for each limit, by "provider/limit". Saved between runs.
pub type Notified = HashMap<String, u8>;

fn level(limit: &Limit) -> u8 {
    match 100.0 - limit.used_percent {
        left if left <= CRITICAL_LEFT => 2,
        left if left <= WARNING_LEFT => 1,
        _ => 0,
    }
}

/// Returns the message to show if this limit just crossed a threshold.
pub fn check(notified: &mut Notified, provider: &str, name: &str, limit: &Limit) -> Option<String> {
    let key = format!("{provider}/{}", limit.name);
    let now = level(limit);
    let before = notified.insert(key, now).unwrap_or(0);
    (now > before).then(|| {
        let left = (100.0 - limit.used_percent).max(0.0);
        format!("{name} {}: {left:.0}% left", limit.name.to_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifies_once_per_level_and_again_after_a_reset() {
        let mut notified = Notified::new();
        let mut at = |used_percent| {
            let limit = Limit { name: "Weekly".into(), used_percent, resets_at: None, window_ms: None };
            check(&mut notified, "claude", "Claude", &limit)
        };
        assert_eq!(at(50.0), None);
        assert_eq!(at(71.0).as_deref(), Some("Claude weekly: 29% left"));
        assert_eq!(at(75.0), None);
        assert!(at(95.0).is_some());
        assert_eq!(at(2.0), None);
        assert!(at(80.0).is_some());
    }
}
