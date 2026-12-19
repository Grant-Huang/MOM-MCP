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
    let endpoint_policy = endpoint_policy(operation);
    let consistency_token = consistency_token(context);
    json!({
        "kind": if from.is_some() || requested.is_some() { "requested_window" } else { "operation_scope" },
        "from_minute": from,
        "requested_to_minute": requested,
        "covered_to_minute": to.or_else(|| historical.and_then(|minute| context["committed_minute"].as_u64().map(|clock| clock.min(minute)))),
        "endpoint_policy": endpoint_policy,
        "consistency_token": consistency_token,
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

fn consistency_token(context: &Value) -> Option<String> {
    let watermark = context.get("watermark")?;
    let events = watermark.get("event_position").and_then(Value::as_u64)?;
    let business = watermark
        .get("business_position")
        .and_then(|value| value.as_i64().or_else(|| value.as_u64().map(|n| n as i64)))?;
    let committed = context.get("committed_minute").and_then(Value::as_u64)?;
    Some(format!("{events}:{business}:{committed}"))
}
