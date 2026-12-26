//! Public names for moments in time.
//!
//! Run tools count committed minutes internally. Everything a bound world publishes states a
//! moment as an RFC 3339 instant instead, so a client reads a simulation and a live source the
//! same way. This module only maps names and card metadata; the values are converted next to the
//! run, which owns the frozen start and time zone rules.
use serde_json::{Value, json};

/// Unit of every published moment, and the time base of the envelope that carries it.
pub const TIME_BASE: &str = "rfc3339";

/// Moments whose internal name does not say so.
const UNMARKED: &[&str] = &["current_due"];

/// The public name of an internal minute field or parameter. `None` when it is not a moment.
/// Durations end in `_minutes` and keep both their name and their unit.
pub fn public_name(name: &str) -> Option<String> {
    let public = match name {
        "minute" | "at_minute" => "at",
        "committed_minute" => "snapshot_time",
        "at_committed_minute" => "at_snapshot_time",
        // Delivery evidence already has a slot for the instant, empty while only minutes are known.
        "deadline_minute" => "deadline",
        _ if UNMARKED.contains(&name) => name,
        _ => {
            let stem = name.strip_suffix("_minute")?;
            // `from`, `to`, `after`, `until` and `as_of` already read as a point in time.
            let bare = ["from", "to", "after", "until", "as_of"]
                .iter()
                .any(|word| stem == *word || stem.ends_with(&format!("_{word}")));
            return Some(if bare || stem.ends_with("_at") {
                stem.to_owned()
            } else {
                format!("{stem}_at")
            });
        }
    };
    Some(public.to_owned())
}

/// Renames only the last segment: `items.due_minute` becomes `items.due_at`.
fn public_path(path: &str) -> Option<String> {
    match path.rsplit_once('.') {
        Some((parent, name)) => public_name(name).map(|name| format!("{parent}.{name}")),
        None => public_name(path),
    }
}

/// What a caller must know about the end of a window before asking.
const WINDOW_END: &str = "窗口终点，不能晚于来源的当前时刻；要读到现在就不填";

/// States the limit of an optional window end, unless the operation describes its own.
pub fn describe_windows(capabilities: &mut Value) {
    // A card without operations must stay without them.
    let operations = capabilities
        .get_mut("operations")
        .and_then(Value::as_array_mut);
    for operation in operations.into_iter().flatten() {
        for parameter in operation["parameters"].as_array_mut().into_iter().flatten() {
            if parameter["name"] == "to_minute"
                && parameter["required"] != true
                && parameter["description"].is_null()
            {
                parameter["description"] = json!(WINDOW_END);
            }
        }
    }
}

/// Rewrites the query descriptions of a run card to match the published replies.
pub fn publish_card(capabilities: &mut Value) {
    let operations = capabilities["operations"].as_array_mut();
    for operation in operations.into_iter().flatten() {
        if operation["kind"] != "query" {
            continue;
        }
        for parameter in operation["parameters"].as_array_mut().into_iter().flatten() {
            let Some(name) = parameter["name"].as_str().and_then(public_name) else {
                continue;
            };
            let description = match parameter["description"].as_str() {
                Some(WINDOW_END) => format!("带时区偏移的 RFC 3339 时刻；{WINDOW_END}"),
                _ => "带时区偏移的 RFC 3339 时刻".to_owned(),
            };
            *parameter = json!({"name":name,"type":"string","required":parameter["required"],
                "max_length":64,"description":description});
        }
        if let Some(fields) = operation["fields"].as_array_mut() {
            // The envelope states the time base once. The run identity stays with the source.
            fields.retain(|field| field["name"] != "time_base" && field["name"] != "run_id");
            // An always-empty instant next to the minute gives way to the converted one.
            let moments: Vec<String> = fields
                .iter()
                .filter_map(|field| public_path(field["name"].as_str()?))
                .collect();
            fields.retain(|field| {
                let name = field["name"].as_str().unwrap_or_default();
                public_path(name).is_some() || !moments.iter().any(|moment| moment == name)
            });
            for field in fields {
                if let Some(name) = field["name"].as_str().and_then(public_path) {
                    field["name"] = json!(name);
                    field["type"] = json!("string");
                    field["unit"] = json!("RFC3339");
                }
            }
        }
        let required = operation
            .get_mut("analysis")
            .and_then(|analysis| analysis["required_parameters"].as_array_mut());
        for name in required.into_iter().flatten() {
            if let Some(public) = name.as_str().and_then(public_name) {
                *name = json!(public);
            }
        }
        // Version 1 of every run contract counted minutes.
        if let Some(contract) = operation["produces"]
            .as_str()
            .and_then(|contract| contract.strip_suffix("@1"))
        {
            operation["produces"] = json!(format!("{contract}@2"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_converted_moment_replaces_its_empty_twin() {
        let mut card = json!({"operations":[{"kind":"query","fields":[
            {"name":"a.deadline","type":"string"},
            {"name":"a.deadline_minute","type":"integer"}]}]});
        publish_card(&mut card);
        assert_eq!(
            card["operations"][0]["fields"],
            json!([{"name":"a.deadline","type":"string","unit":"RFC3339"}])
        );
    }

    #[test]
    fn moments_are_renamed_and_durations_are_not() {
        for (internal, public) in [
            ("minute", "at"),
            ("at_minute", "at"),
            ("from_minute", "from"),
            ("baseline_to_minute", "baseline_to"),
            ("next_after_minute", "next_after"),
            ("plan_as_of_minute", "plan_as_of"),
            ("committed_minute", "snapshot_time"),
            ("at_committed_minute", "at_snapshot_time"),
            ("due_minute", "due_at"),
            ("deadline_minute", "deadline"),
            ("due_at_minute", "due_at"),
            ("current_due", "current_due"),
        ] {
            assert_eq!(public_name(internal).as_deref(), Some(public), "{internal}");
        }
        for name in [
            "delay_minutes",
            "minutes",
            "bucket_minutes",
            "from",
            "at_business_cursor",
        ] {
            assert_eq!(public_name(name), None, "{name}");
        }
    }

    #[test]
    fn an_optional_window_end_states_its_limit_in_both_time_bases() {
        let mut card = json!({"operations":[{"kind":"query","parameters":[
            {"name":"from_minute","type":"integer","required":false},
            {"name":"to_minute","type":"integer","required":false}]}]});
        describe_windows(&mut card);
        let end = &card["operations"][0]["parameters"][1];
        assert_eq!(end["description"], WINDOW_END);
        publish_card(&mut card);
        let parameters = &card["operations"][0]["parameters"];
        assert_eq!(parameters[1]["name"], "to");
        assert!(
            parameters[1]["description"]
                .as_str()
                .unwrap()
                .ends_with(WINDOW_END)
        );
        assert_eq!(parameters[0]["description"], "带时区偏移的 RFC 3339 时刻");
    }

    #[test]
    fn a_published_card_has_no_minute_moments_left() {
        let mut card = json!({"operations":[
            {"id":"a","kind":"query","produces":"a@1",
             "parameters":[{"name":"from_minute","type":"integer","required":true,"min_value":0},
                 {"name":"limit","type":"integer","required":false}],
             "fields":[{"name":"time_base","type":"string"},
                 {"name":"items.due_minute","type":"integer","unit":"run_virtual_minute","nullable":true},
                 {"name":"items.delay_minutes","type":"integer","unit":"min"}],
             "analysis":{"required_parameters":["from_minute"]}},
            {"id":"b","kind":"observe","mode":"list"}]});
        publish_card(&mut card);
        let query = &card["operations"][0];
        assert_eq!(query["produces"], "a@2");
        assert_eq!(query["parameters"][0]["name"], "from");
        assert_eq!(query["parameters"][0]["type"], "string");
        assert!(query["parameters"][0].get("min_value").is_none());
        assert_eq!(query["parameters"][1]["type"], "integer");
        assert_eq!(
            query["fields"],
            json!([{"name":"items.due_at","type":"string","unit":"RFC3339","nullable":true},
                {"name":"items.delay_minutes","type":"integer","unit":"min"}])
        );
        assert_eq!(query["analysis"]["required_parameters"], json!(["from"]));
        assert_eq!(
            card["operations"][1],
            json!({"id":"b","kind":"observe","mode":"list"})
        );
    }
}
