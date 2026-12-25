//! The `backup_interval_hours` setting: [`clamp_interval`].
//!
//! Ports the schedule half of `downtify/core/backup.py`. The build / read /
//! restore half (writing the gzip JSON file, `missing_songs`, `due`) belongs to
//! the backups slice (`API-29`) and is not ported here.

use serde_json::Value;

/// How often scheduled backups may run, in hours (`0`: off) — `INTERVALS`.
pub const INTERVALS: [i64; 4] = [0, 24, 72, 168];

/// A valid schedule in hours: one of [`INTERVALS`], else off
/// (`backup.clamp_interval`).
pub fn clamp_interval(value: &Value) -> i64 {
    let hours = match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64)),
        // `int(text)`: Python strips whitespace; a decimal string is rejected.
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    };
    match hours {
        Some(hours) if INTERVALS.contains(&hours) => hours,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_known_interval_sticks() {
        assert_eq!(clamp_interval(&json!(0)), 0);
        assert_eq!(clamp_interval(&json!(24)), 24);
        assert_eq!(clamp_interval(&json!(72)), 72);
        assert_eq!(clamp_interval(&json!(168)), 168);
        // A numeric string is a number.
        assert_eq!(clamp_interval(&json!("168")), 168);
        // Anything else is off.
        assert_eq!(clamp_interval(&json!(5)), 0);
        assert_eq!(clamp_interval(&json!(-1)), 0);
        assert_eq!(clamp_interval(&json!("5.5")), 0);
        assert_eq!(clamp_interval(&json!("off")), 0);
        assert_eq!(clamp_interval(&json!(null)), 0);
    }
}
