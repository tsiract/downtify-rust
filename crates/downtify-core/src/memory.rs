//! The `memory_budget_gb` setting: [`parse_budget_gb`].
//!
//! Ports the validation half of `downtify/maintenance/memory.py`. The reading
//! half (cgroup probes, [`MemoryReading`], the pressure levels, the
//! recommendation) belongs to the maintenance slice and is not ported here.

use serde_json::Value;

/// Not a number at all (`parse_budget_gb`).
const MUST_BE_NUMBER: &str = "Memory budget must be a number";
/// Outside the accepted range (`parse_budget_gb`).
const OUT_OF_RANGE: &str = "Memory budget must be between 0 and 1024 GB";

/// `memory_budget_gb`: a number from 0 (automatic) to 1024, kept to one
/// decimal. A whole result is stored as an integer, like Python's
/// `int(number) if number == int(number)`. Anything else is an error whose
/// message becomes the `400` detail (`memory.parse_budget_gb`).
pub fn parse_budget_gb(value: &Value) -> Result<Value, String> {
    if value.is_boolean() {
        return Err(MUST_BE_NUMBER.to_string());
    }
    let number = match value {
        Value::Number(number) => number.as_f64(),
        // `float(text)`: Python strips whitespace and accepts `inf`/`nan`.
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(number) = number else {
        return Err(MUST_BE_NUMBER.to_string());
    };
    // `inf`/`nan` fail this test too, exactly like Python.
    if !(0.0..=1024.0).contains(&number) {
        return Err(OUT_OF_RANGE.to_string());
    }
    let rounded = (number * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        Ok(Value::from(rounded as i64))
    } else {
        Ok(Value::from(rounded))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_whole_budget_is_stored_as_an_integer() {
        assert_eq!(parse_budget_gb(&json!(0)), Ok(json!(0)));
        assert_eq!(parse_budget_gb(&json!(1024)), Ok(json!(1024)));
        assert_eq!(parse_budget_gb(&json!(4.0)), Ok(json!(4)));
        assert_eq!(parse_budget_gb(&json!("8")), Ok(json!(8)));
    }

    #[test]
    fn a_fractional_budget_is_rounded_to_one_decimal() {
        assert_eq!(parse_budget_gb(&json!(4.5)), Ok(json!(4.5)));
        assert_eq!(parse_budget_gb(&json!(4.56)), Ok(json!(4.6)));
        assert_eq!(parse_budget_gb(&json!(4.44)), Ok(json!(4.4)));
    }

    #[test]
    fn out_of_range_or_unparseable_is_rejected() {
        assert_eq!(parse_budget_gb(&json!(-1)), Err(OUT_OF_RANGE.to_string()));
        assert_eq!(parse_budget_gb(&json!(2000)), Err(OUT_OF_RANGE.to_string()));
        assert_eq!(
            parse_budget_gb(&json!(true)),
            Err(MUST_BE_NUMBER.to_string())
        );
        assert_eq!(
            parse_budget_gb(&json!("lots")),
            Err(MUST_BE_NUMBER.to_string())
        );
        assert_eq!(
            parse_budget_gb(&json!(null)),
            Err(MUST_BE_NUMBER.to_string())
        );
        assert_eq!(
            parse_budget_gb(&json!([1])),
            Err(MUST_BE_NUMBER.to_string())
        );
    }
}
