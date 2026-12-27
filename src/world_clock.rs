//! Converts between the committed minutes of a run and the instants its world publishes.
//!
//! The run's frozen start and time zone rules decide every value, so the same minute always
//! has the same instant. Nothing here moves or writes the run.
use std::collections::HashMap;

use chrono::DateTime;
use mom_mcp::mes_world::instants::{self, public_name};
use serde_json::{Map, Value, json};

use crate::production_settings::RunSettings;

/// Query envelopes stay below the client's 262144 character limit.
const MAX_REPLY_BYTES: usize = 240 * 1024;

pub(crate) struct WorldClock(RunSettings);

impl WorldClock {
    /// A run without a usable start or rules has no instants. It is refused, never given a date.
    pub(crate) fn new(settings: RunSettings) -> anyhow::Result<Self> {
        settings.local_time(0).map_err(|_| {
            anyhow::anyhow!("The run has no usable production start and must be created again")
        })?;
        Ok(Self(settings))
    }

    /// Public query arguments to the ones the run tools take. The error is the first invalid name.
    pub(crate) fn arguments(
        &self,
        operation: &str,
        arguments: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        arguments
            .iter()
            .map(|(name, value)| {
                self.argument(operation, name, value)
                    .ok_or_else(|| name.clone())
            })
            .collect()
    }

    fn argument(&self, operation: &str, name: &str, value: &Value) -> Option<(String, Value)> {
        // Internal names are not a second way in.
        if public_name(name).is_some() {
            return None;
        }
        let Some((internal, rounding)) = internal_name(name) else {
            return Some((name.to_owned(), value.clone()));
        };
        let minute = self.minute(value.as_str()?, rounding)?;
        let minute = minute - window_shift(operation, &internal);
        // A window may open before the run, whose start is the opening state. The reply
        // states the start it used. Every other moment must lie inside the run.
        let minute = if internal.ends_with("from_minute") {
            minute.max(0)
        } else {
            minute
        };
        Some((internal, json!(u64::try_from(minute).ok()?)))
    }

    fn minute(&self, text: &str, rounding: Rounding) -> Option<i64> {
        let instant = DateTime::parse_from_rfc3339(text).ok()?;
        let millis = instant
            .timestamp_millis()
            .checked_sub(self.0.start_seconds().checked_mul(1000)?)?;
        let floor = millis.div_euclid(60_000);
        let whole = millis.rem_euclid(60_000) == 0;
        match rounding {
            Rounding::Down => Some(floor),
            // Facts are stamped on whole minutes, so the first one at or after a bound is exact.
            Rounding::Up => Some(floor + i64::from(!whole)),
            Rounding::Exact => whole.then_some(floor),
        }
    }

    /// Rewrites a reply in place. `operation` is empty for observations and events.
    pub(crate) fn publish(&self, operation: &str, reply: &mut Value) -> anyhow::Result<()> {
        if reply["ok"] != true {
            // A refused argument is named the way the caller wrote it.
            if let Some(public) = reply
                .get("field")
                .and_then(Value::as_str)
                .and_then(public_name)
            {
                reply["field"] = json!(public);
                if reply.get("message").is_some() {
                    reply["message"] = json!(format!("Invalid {public}"));
                }
            }
            return Ok(());
        }
        let mut writer = Writer {
            clock: self,
            operation,
            known: HashMap::new(),
        };
        for part in ["data", "objects", "events"] {
            if let Some(value) = reply.get_mut(part) {
                writer.rewrite(value)?;
            }
        }
        if let Some(coverage) = reply
            .get_mut("time_context")
            .and_then(|context| context.get_mut("coverage"))
        {
            writer.rewrite(coverage)?;
            if !coverage["endpoint_policy"].is_null() {
                coverage["endpoint_policy"] = json!("half_open_exclusive_end");
            }
        }
        for event in reply["events"].as_array_mut().into_iter().flatten() {
            if let Some(minute) = event
                .as_object_mut()
                .and_then(|event| event.remove("clock"))
            {
                event["occurred_at"] = writer.instant(&minute)?;
            }
        }
        let envelope = reply.as_object_mut().expect("reply object");
        // The committed minute stays in time_context for replay; readers get the instant.
        envelope.remove("clock");
        envelope.insert("time_base".into(), json!(instants::TIME_BASE));
        if let Some(data) = envelope.get_mut("data").and_then(Value::as_object_mut) {
            data.remove("run_id");
            data.remove("time_base");
            if data.contains_key("endpoint_policy") {
                data.insert("endpoint_policy".into(), json!("half_open_exclusive_end"));
            }
        }
        if serde_json::to_vec(reply)?.len() > MAX_REPLY_BYTES {
            *reply = json!({"ok":false,"protocol_version":crate::world::PROTOCOL_VERSION,
                "code":"WORLD_UNAVAILABLE","message":"The result exceeds its size limit"});
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Rounding {
    /// The state in force at an instant is that of the last commit before it.
    Down,
    /// Window bounds.
    Up,
    /// A snapshot is named by its own instant.
    Exact,
}

fn internal_name(public: &str) -> Option<(String, Rounding)> {
    match public {
        "at_snapshot_time" => Some(("at_committed_minute".into(), Rounding::Exact)),
        "at" | "after" | "plan_as_of" => Some((format!("{public}_minute"), Rounding::Down)),
        _ if ["from", "to"]
            .iter()
            .any(|word| public == *word || public.ends_with(&format!("_{word}"))) =>
        {
            Some((format!("{public}_minute"), Rounding::Up))
        }
        _ => None,
    }
}

/// Published windows are always `[from, to)`. Stock movements are kept as `(from, to]` and cycle
/// counts as `[from, to]`, so those bounds move by one minute to select the same records.
fn window_shift(operation: &str, internal: &str) -> i64 {
    use mom_mcp::mes_world::INVENTORY_CYCLE_COUNT;
    let bound = matches!(
        internal,
        "from_minute" | "to_minute" | "requested_to_minute" | "covered_to_minute"
    );
    i64::from(
        bound
            && operation.starts_with("mes.warehouse.")
            && !(operation == INVENTORY_CYCLE_COUNT && internal == "from_minute"),
    )
}

struct Writer<'a> {
    clock: &'a WorldClock,
    operation: &'a str,
    /// Lists repeat the same few minutes, and each conversion walks the zone rules.
    known: HashMap<u64, Value>,
}

impl Writer<'_> {
    fn instant(&mut self, minute: &Value) -> anyhow::Result<Value> {
        if minute.is_null() {
            return Ok(Value::Null);
        }
        let minute = minute
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("a published moment is not a committed minute"))?;
        if let Some(known) = self.known.get(&minute) {
            return Ok(known.clone());
        }
        let instant = json!(self.clock.0.local_time(minute)?.to_rfc3339());
        self.known.insert(minute, instant.clone());
        Ok(instant)
    }

    fn rewrite(&mut self, value: &mut Value) -> anyhow::Result<()> {
        match value {
            Value::Array(rows) => rows.iter_mut().try_for_each(|row| self.rewrite(row)),
            Value::Object(row) => {
                let moments: Vec<(String, String)> = row
                    .keys()
                    .filter_map(|name| Some((name.clone(), public_name(name)?)))
                    .collect();
                for (name, public) in moments {
                    let mut minute = row.remove(&name).unwrap_or_default();
                    let shift = window_shift(self.operation, &name).unsigned_abs();
                    if let Some(bound) = minute.as_u64().filter(|_| shift > 0) {
                        minute = json!(bound + shift);
                    }
                    let instant = self.instant(&minute)?;
                    // Some facts already carry an empty instant next to the minute.
                    if row.get(&public).is_none_or(Value::is_null) {
                        row.insert(public, instant);
                    }
                }
                for (name, child) in row.iter_mut() {
                    if name == "points" {
                        self.points(child)?;
                    }
                    self.rewrite(child)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Trend series are `[minute, value]` pairs. Other `points` are lists of objects.
    fn points(&mut self, value: &mut Value) -> anyhow::Result<()> {
        for point in value.as_array_mut().into_iter().flatten() {
            if let Some([minute, _]) = point.as_array_mut().map(Vec::as_mut_slice) {
                *minute = self.instant(minute)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-01 00:00 in Vancouver, two hours before the clocks go back.
    const START: &str = "2026-11-01T07:00:00Z";

    fn clock() -> WorldClock {
        let start = DateTime::parse_from_rfc3339(START).unwrap().timestamp();
        let settings = json!({"start_seconds":start,"calendar":{"site_id":"SITE-A",
            "active_version":1,"timezone":"America/Vancouver","work_centers":[],"shifts":[]}});
        WorldClock::new(serde_json::from_value(settings).unwrap()).unwrap()
    }

    fn arguments(operation: &str, value: Value) -> Option<Value> {
        clock()
            .arguments(operation, value.as_object().unwrap())
            .ok()
            .map(Value::Object)
    }

    fn published(operation: &str, data: Value) -> Value {
        let mut reply = json!({"ok":true,"data":data});
        clock().publish(operation, &mut reply).unwrap();
        reply["data"].take()
    }

    #[test]
    fn every_minute_has_its_own_instant_and_comes_back_unchanged() {
        // Covers midnight and the repeated hour, where only the offset tells two minutes apart.
        let mut seen = std::collections::BTreeSet::new();
        for minute in 0..1600_u64 {
            let instant = published("mes.x", json!({"due_minute":minute}))["due_at"].clone();
            assert!(seen.insert(instant.to_string()), "{instant}");
            assert_eq!(
                arguments(
                    "mes.x",
                    json!({"from":instant,"at":instant,"at_snapshot_time":instant})
                ),
                Some(json!({"from_minute":minute,"at_minute":minute,"at_committed_minute":minute}))
            );
        }
        let at = |minute: u64| published("mes.x", json!({"minute":minute}))["at"].clone();
        assert_eq!(at(60), "2026-11-01T01:00:00-07:00");
        assert_eq!(at(120), "2026-11-01T01:00:00-08:00");
        assert_eq!(at(1500), "2026-11-02T00:00:00-08:00");
    }

    #[test]
    fn bounds_between_two_minutes_select_the_same_facts() {
        // [00:00:30, 00:02:30) holds the facts of minutes 1 and 2, which is [1, 3).
        assert_eq!(
            arguments(
                "mes.x",
                json!({"from":"2026-11-01T07:00:30Z","to":"2026-11-01T07:02:30Z",
                "after":"2026-11-01T07:02:30Z"})
            ),
            Some(json!({"from_minute":1,"to_minute":3,"after_minute":2}))
        );
        assert_eq!(
            arguments("mes.x", json!({"from":"2026-10-01T00:00:00Z"})),
            Some(json!({"from_minute":0}))
        );
        for refused in [
            json!({"at_snapshot_time":"2026-11-01T07:00:30Z"}),
            json!({"to":"2026-10-01T00:00:00Z"}),
            json!({"from":"2026-11-01T07:00:00"}),
            json!({"from":5}),
            json!({"from_minute":5}),
        ] {
            assert_eq!(arguments("mes.x", refused.clone()), None, "{refused}");
        }
    }

    #[test]
    fn stock_windows_publish_the_same_half_open_shape() {
        let window = json!({"from":"2026-11-01T07:10:00Z","to":"2026-11-01T07:20:00Z"});
        // Movements in (9, 19] are those of [10, 20).
        assert_eq!(
            arguments("mes.warehouse.read_inventory_window", window.clone()),
            Some(json!({"from_minute":9,"to_minute":19}))
        );
        // Counts are taken in [10, 19].
        assert_eq!(
            arguments("mes.warehouse.read_inventory_cycle_count", window),
            Some(json!({"from_minute":10,"to_minute":19}))
        );
        let shown = json!({"from":"2026-11-01T00:10:00-07:00","to":"2026-11-01T00:20:00-07:00"});
        assert_eq!(
            published(
                "mes.warehouse.read_inventory_window",
                json!({"from_minute":9,"to_minute":19})
            ),
            shown
        );
        assert_eq!(
            published(
                "mes.warehouse.read_inventory_cycle_count",
                json!({"from_minute":10,"to_minute":19})
            ),
            shown
        );
    }

    #[test]
    fn replies_keep_durations_gaps_and_open_ends() {
        assert_eq!(
            published(
                "mes.x",
                json!({"run_id":"r","time_base":"run_virtual_minute",
                "committed_minute":2,"items":[{"end_minute":null,"delay_minutes":4,
                    "completed_at":null,"completed_minute":1}],
                "trend":{"series":[{"points":[[1,5],[2,null]]}]}})
            ),
            json!({"snapshot_time":"2026-11-01T00:02:00-07:00",
                "items":[{"end_at":null,"delay_minutes":4,"completed_at":"2026-11-01T00:01:00-07:00"}],
                "trend":{"series":[{"points":[["2026-11-01T00:01:00-07:00",5],
                    ["2026-11-01T00:02:00-07:00",null]]}]}})
        );
        let mut events =
            json!({"ok":true,"events":[{"clock":1,"kind":"x","payload":{"due_minute":2}}]});
        clock().publish("", &mut events).unwrap();
        assert_eq!(
            events["events"][0],
            json!({"kind":"x","occurred_at":"2026-11-01T00:01:00-07:00",
            "payload":{"due_at":"2026-11-01T00:02:00-07:00"}})
        );
        assert_eq!(events["time_base"], "rfc3339");
        let mut refused = json!({"ok":false,"code":"NOT_VISIBLE"});
        clock().publish("mes.x", &mut refused).unwrap();
        assert_eq!(refused, json!({"ok":false,"code":"NOT_VISIBLE"}));
    }
}
