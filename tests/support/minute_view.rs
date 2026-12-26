//! Reads a published world in run minutes, so business checks can name exact commits.
//!
//! Written without the server's own conversion: it uses nothing but the start stated in each
//! reply. Checks that pass through it therefore also prove that every published instant is the
//! instant of its commit. The published form itself is checked against the card and in
//! `tests/world_protocol.rs`.
use chrono::{DateTime, TimeDelta};
use serde_json::{Map, Value, json};

/// `(minute name, published name)` where the pair does not follow from the suffix.
const NAMES: &[(&str, &str)] = &[
    ("minute", "at"),
    ("committed_minute", "snapshot_time"),
    ("at_committed_minute", "at_snapshot_time"),
    ("deadline_minute", "deadline"),
];
const BARE: &[&str] = &["from", "to", "after", "until", "as_of"];

fn bare(stem: &str) -> bool {
    BARE.iter()
        .any(|word| stem == *word || stem.ends_with(&format!("_{word}")))
}

/// Stock windows are kept as `(from, to]`, cycle counts as `[from, to]`.
fn shift(operation: &str, minute_name: &str) -> i64 {
    match minute_name {
        "from_minute" if operation.ends_with("cycle_count") => 0,
        "from_minute" | "to_minute" | "requested_to_minute" | "covered_to_minute" => {
            i64::from(operation.starts_with("mes.warehouse."))
        }
        _ => 0,
    }
}

/// Published arguments for arguments written in minutes. `start` is the anchor's `start_utc`.
pub fn arguments(operation: &str, arguments: &mut Map<String, Value>, start: &str) {
    let start = DateTime::parse_from_rfc3339(start).unwrap();
    let minutes: Vec<_> = arguments
        .keys()
        .filter(|name| name.ends_with("_minute"))
        .cloned()
        .collect();
    for name in minutes {
        let value = arguments.remove(&name).unwrap();
        let public = match name.as_str() {
            "at_minute" => "at",
            name => NAMES
                .iter()
                .find(|(minute, _)| *minute == name)
                .map_or_else(|| name.strip_suffix("_minute").unwrap(), |pair| pair.1),
        };
        let value = match value.as_i64() {
            Some(minute) => {
                let instant = TimeDelta::try_minutes(minute + shift(operation, &name))
                    .and_then(|elapsed| start.checked_add_signed(elapsed));
                instant.map_or(json!(minute), |instant| json!(instant.to_rfc3339()))
            }
            None => value,
        };
        arguments.insert(public.into(), value);
    }
}

/// The same, taking the start from any reply of the world.
pub fn published(operation: &str, minutes: Value, reply: &Value) -> Value {
    let mut published = minutes.as_object().unwrap().clone();
    let start = reply["time_context"]["anchor"]["start_utc"].as_str();
    arguments(operation, &mut published, start.unwrap());
    Value::Object(published)
}

/// The payload of one published event in run minutes.
pub fn payload(page: &Value, index: usize) -> Value {
    let start = page["time_context"]["anchor"]["start_utc"].as_str();
    let start = DateTime::parse_from_rfc3339(start.unwrap()).unwrap();
    let mut payload = page["events"][index]["payload"].clone();
    rewrite(&mut payload, "", start.timestamp());
    payload
}

/// Turns `data` and the coverage of a published query reply back into run minutes. The published
/// data stays available under `published`.
pub fn reply(response: &mut Value) {
    if response["ok"] != true || response["time_base"] != "rfc3339" {
        return;
    }
    let start = response["time_context"]["anchor"]["start_utc"].as_str();
    let start = DateTime::parse_from_rfc3339(start.unwrap())
        .unwrap()
        .timestamp();
    let operation = response["operation"].as_str().unwrap().to_owned();
    response["published"] = response["data"].clone();
    rewrite(&mut response["data"], &operation, start);
    rewrite(&mut response["time_context"]["coverage"], &operation, start);
}

fn minute(value: &Value, start: i64) -> Option<i64> {
    let seconds = DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()?
        .timestamp()
        - start;
    assert_eq!(seconds % 60, 0, "{value} is not the instant of a commit");
    Some(seconds / 60)
}

fn minute_name(public: &str) -> Option<String> {
    if let Some((name, _)) = NAMES.iter().find(|pair| pair.1 == public) {
        return Some((*name).into());
    }
    if bare(public) {
        return Some(format!("{public}_minute"));
    }
    public
        .strip_suffix("_at")
        .map(|stem| format!("{stem}_minute"))
}

fn rewrite(value: &mut Value, operation: &str, start: i64) {
    match value {
        Value::Array(rows) => rows
            .iter_mut()
            .for_each(|row| rewrite(row, operation, start)),
        Value::Object(row) => {
            for (name, _) in row.iter() {
                assert!(!name.ends_with("_minute"), "{operation} published {name}");
            }
            if let Some(due) = row.get("current_due").and_then(|due| minute(due, start)) {
                row["current_due"] = json!(due);
            }
            let names: Vec<_> = row.keys().cloned().collect();
            for public in names {
                let Some(name) = minute_name(&public) else {
                    continue;
                };
                // Unit conversions also have a `from` and a `to`. They are not moments.
                let read = match &row[&public] {
                    Value::Null => Value::Null,
                    text => match minute(text, start) {
                        Some(minute) => json!(minute - shift(operation, &name)),
                        None => continue,
                    },
                };
                row.remove(&public);
                row.insert(name, read);
            }
            for (name, child) in row.iter_mut() {
                if name == "points" {
                    for point in child.as_array_mut().into_iter().flatten() {
                        if let Some(pair) = point.as_array_mut() {
                            pair[0] = json!(minute(&pair[0], start).unwrap());
                        }
                    }
                }
                rewrite(child, operation, start);
            }
        }
        _ => {}
    }
}
