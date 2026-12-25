//! Records of what a person confirmed about a field: does it mean what this customer calls the
//! metric? A record holds definitions only, never business values.
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Confirmed,
    Mismatch,
}

/// One line of the file. The last version of a `record_id` wins.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    record_id: String,
    version: u32,
    operation: String,
    field: String,
    /// The customer's name for the metric and how the customer defines it.
    metric: String,
    definition: String,
    status: Verdict,
    /// What the person looked at. A later difference makes the record stale.
    binding: String,
    mapping_version: String,
    field_definition: Value,
    /// Kept in the file for audit and never sent to clients.
    #[serde(rename = "confirmed_by")]
    _confirmed_by: String,
    #[serde(rename = "confirmed_at")]
    _confirmed_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    records: Vec<Record>,
}

pub fn load(path: &Path) -> anyhow::Result<Vec<Record>> {
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= MAX_FILE_BYTES,
        "The alignment file is too large"
    );
    let file: File = serde_json::from_slice(&std::fs::read(path)?)?;
    Ok(file.records)
}

/// The state of every record for this operation, then the key fields nobody has checked.
pub fn states(records: &[Record], card: &Value, operation: &str, key_fields: &[&str]) -> Value {
    let applies = |record: &&Record| record.operation == operation;
    let mut states: Vec<Value> = records
        .iter()
        .filter(applies)
        .filter(|record| {
            !records
                .iter()
                .any(|other| other.record_id == record.record_id && other.version > record.version)
        })
        .map(|record| {
            let current = record.binding == card["binding"]["id"]
                && record.mapping_version == card["source"]["mapping_version"]
                && field(card, operation, &record.field) == Some(&record.field_definition);
            let status = match (current, record.status) {
                (false, _) => "stale",
                (true, Verdict::Confirmed) => "confirmed",
                (true, Verdict::Mismatch) => "mismatch",
            };
            json!({"field":record.field,"status":status,"record_id":record.record_id,
                "version":record.version,"metric":record.metric,"definition":record.definition})
        })
        .collect();
    for name in key_fields {
        if states.iter().all(|state| state["field"] != *name) {
            states.push(json!({"field":name,"status":"unconfirmed"}));
        }
    }
    json!(states)
}

fn field<'a>(card: &'a Value, operation: &str, name: &str) -> Option<&'a Value> {
    card["operations"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"] == operation)?["fields"]
        .as_array()?
        .iter()
        .find(|field| field["name"] == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPERATION: &str = "mes.equipment.read_state_intervals";

    fn card() -> Value {
        json!({"binding":{"id":"line-A"},"source":{"mapping_version":"v1"},"operations":[
            {"id":OPERATION,"fields":[{"name":"items.state","type":"string","meaning":"state"}]}]})
    }

    fn record(version: u32, status: &str) -> Value {
        json!({"record_id":"stop-time","version":version,"operation":OPERATION,
            "field":"items.state","metric":"停机时长","definition":"只算故障和维修","status":status,
            "binding":"line-A","mapping_version":"v1",
            "field_definition":{"name":"items.state","type":"string","meaning":"state"},
            "confirmed_by":"FDE-7","confirmed_at":"2026-12-25T00:00:00Z"})
    }

    fn check(records: Value, card: &Value) -> Value {
        let records: Vec<Record> = serde_json::from_value(records).unwrap();
        states(&records, card, OPERATION, &["items.state"])
    }

    #[test]
    fn a_record_counts_until_the_source_mapping_or_field_changes() {
        assert_eq!(
            check(json!([]), &card()),
            json!([{"field":"items.state","status":"unconfirmed"}])
        );
        let confirmed = check(json!([record(1, "confirmed")]), &card());
        assert_eq!(confirmed[0]["status"], "confirmed");
        assert_eq!(confirmed[0]["metric"], "停机时长");
        assert!(!confirmed.to_string().contains("FDE-7"));
        for (pointer, value) in [
            ("/binding/id", "line-B"),
            ("/source/mapping_version", "v2"),
            ("/operations/0/fields/0/meaning", "another meaning"),
        ] {
            let mut changed = card();
            *changed.pointer_mut(pointer).unwrap() = json!(value);
            let states = check(json!([record(1, "confirmed")]), &changed);
            assert_eq!(states[0]["status"], "stale", "{pointer}");
        }
    }

    #[test]
    fn only_the_latest_version_of_a_record_is_reported() {
        let states = check(
            json!([record(2, "mismatch"), record(1, "confirmed")]),
            &card(),
        );
        assert_eq!(states.as_array().unwrap().len(), 1);
        assert_eq!(states[0]["status"], "mismatch");
        assert_eq!(states[0]["version"], 2);
    }
}
