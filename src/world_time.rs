use serde_json::{Value, json};

use crate::production_settings::RunSettings;

pub(crate) fn run(
    settings: Option<&RunSettings>,
    minute: u64,
    events: usize,
    business_cursor: i64,
) -> Value {
    let business_as_of = settings
        .and_then(|settings| settings.local_time(minute).ok())
        .map(|time| time.to_rfc3339());
    json!({
        "version": 1, "kind": "run",
        "committed_minute": minute, "business_as_of": business_as_of,
        "captured_at": mom_mcp::mes_world::captured_at(),
        "watermark": {"kind":"run_commit","event_position":events,"business_position":business_cursor},
        "anchor": settings.map(RunSettings::time_anchor),
    })
}

pub(crate) fn coverage(operation: &str, arguments: &Value, data: &Value, context: &Value) -> Value {
    let from = data["from_minute"].as_u64();
    let to = data["to_minute"].as_u64();
    let requested = arguments["to_minute"]
        .as_u64()
        .or(arguments["at_minute"].as_u64());
    let historical = arguments["at_minute"].as_u64();
    let endpoint_policy = from.zip(to).map(|_| endpoint_policy(operation));
    json!({
        "kind": if from.is_some() || requested.is_some() { "requested_window" } else { "operation_scope" },
        "from_minute": from,
        "requested_to_minute": requested,
        "covered_to_minute": to.or_else(|| historical.and_then(|minute| context["committed_minute"].as_u64().map(|clock| clock.min(minute)))),
        "endpoint_policy": endpoint_policy,
    })
}

fn endpoint_policy(operation: &str) -> &'static str {
    // Warehouse overview/window reads still use an inclusive end minute. Equipment,
    // quality, and lean duration/event windows are half-open `[from, to)`.
    if operation.contains("warehouse") {
        "inclusive_end"
    } else {
        "half_open_exclusive_end"
    }
}

pub(crate) fn consistency_token(context: &Value) -> Option<String> {
    let watermark = context.get("watermark")?;
    if watermark["kind"] != "run_commit" {
        return None;
    }
    let timeline = context["timeline_version"].as_str()?;
    let events = watermark["event_position"].as_u64()?;
    let business = watermark["business_position"].as_i64()?;
    let committed = context["committed_minute"].as_u64()?;
    Some(format!("{timeline}:{events}:{business}:{committed}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consistency_token_requires_matching_timeline_and_commit() {
        let mut context = run(None, 20, 7, 11);
        assert!(consistency_token(&context).is_none());
        context["timeline_version"] = json!("a");
        let first = consistency_token(&context).unwrap();
        context["timeline_version"] = json!("b");
        assert_ne!(consistency_token(&context).unwrap(), first);
        context["timeline_version"] = json!("a");
        context["watermark"]["business_position"] = json!(12);
        assert_ne!(consistency_token(&context).unwrap(), first);
        context["watermark"]["kind"] = json!("run_lower_bound");
        assert!(consistency_token(&context).is_none());
    }
}
