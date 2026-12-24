use std::collections::BTreeMap;

use anyhow::Context;
use rusqlite::{OptionalExtension, Transaction, params, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};

use crate::{production_settings::RunSettings, simulation::Simulation};

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS scenario_run_snapshots (
        id TEXT PRIMARY KEY,
        run TEXT NOT NULL REFERENCES scenario_runs(id),
        idempotency_key TEXT NOT NULL,
        receipt TEXT NOT NULL,
        payload TEXT NOT NULL,
        UNIQUE(run,idempotency_key)
    );
    CREATE TABLE IF NOT EXISTS scenario_snapshot_restores (
        scope TEXT NOT NULL,
        idempotency_key TEXT NOT NULL,
        snapshot TEXT NOT NULL REFERENCES scenario_run_snapshots(id),
        receipt TEXT NOT NULL,
        PRIMARY KEY(scope,idempotency_key)
    );";

// The other run tables are captured explicitly (settings, fingerprint, DES and
// source metadata) or remain audit records of the source run (write and advance receipts).
const BUSINESS_TABLES: &[&str] = &[
    "scenario_holds",
    "fabrication_runs",
    "assembly_runs",
    "smt_runs",
    "mes_runs",
    "scenario_created_orders",
    "stock_receipt_inspections",
    "stock_receipt_releases",
    "stock_receipt_dispositions",
    "stock_operation_issues",
    "stock_transfers",
    "stock_lot_splits",
    "stock_quality_holds",
    "stock_receipt_reversals",
    "stock_transfer_reversals",
    "stock_operation_returns",
    "stock_operation_reversals",
    "stock_reservations",
    "stock_receipts",
    "stock_work_order_output",
    "order_definition_snapshots",
    "master_routes",
    "master_boms",
    "master_items",
    "master_item_sequences",
    "master_item_revisions",
    "quality_inspection_plans",
    "quality_inspections",
    "quality_machining_inspections",
    "quality_measurements",
    "quality_inspection_results",
    "quality_nonconformances",
];

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Watermarks {
    pub(crate) committed_minute: u64,
    pub(crate) event_cursor: u64,
    pub(crate) business_cursor: u64,
}

#[derive(Deserialize)]
pub(crate) struct SavedState {
    pub(crate) format_version: u32,
    pub(crate) definition: Value,
    pub(crate) seed: String,
    pub(crate) settings: Option<RunSettings>,
    pub(crate) des: Option<Simulation>,
    pub(crate) scenario_fingerprint: String,
    pub(crate) watermarks: Watermarks,
    tables: BTreeMap<String, Vec<Value>>,
}

// Older version-one snapshots may predate analysis tables.
const OPTIONAL_TABLES: &[&str] = &[
    "quality_analysis_facts",
    "planning_facts",
    "warehouse_commit_minutes",
    "warehouse_event_postings",
    "stock_usage_issues",
    "warehouse_cycle_count_freezes",
    "process_sampling_state",
    "process_sample_buckets",
    "process_alarm_events",
    "process_meter_minutes",
    "stock_operation_return_recording",
];

impl SavedState {
    pub(crate) fn matches_format(&self) -> bool {
        self.format_version == 1
            && self.watermarks.committed_minute
                == self.des.as_ref().map_or(0, |des| des.timeline.clock)
            && self.watermarks.event_cursor
                == self
                    .des
                    .as_ref()
                    .map_or(0, |des| des.timeline.event_cursor() as u64)
            && BUSINESS_TABLES
                .iter()
                .all(|table| self.tables.contains_key(*table))
    }

    pub(crate) fn restore_rows(&self, tx: &Transaction<'_>, run: &str) -> anyhow::Result<()> {
        if let Some(settings) = &self.settings {
            tx.execute(
                "INSERT INTO scenario_run_settings (run,snapshot) VALUES (?1,?2)",
                params![run, serde_json::to_string(settings)?],
            )?;
        }
        if let Some(des) = &self.des {
            tx.execute(
                "INSERT INTO des_runs (run,state) VALUES (?1,?2)",
                params![run, serde_json::to_string(des)?],
            )?;
        }
        tx.execute(
            "INSERT INTO scenario_factory_fingerprints (run,fingerprint) VALUES (?1,?2)",
            params![run, self.scenario_fingerprint],
        )?;
        for &table in BUSINESS_TABLES.iter().chain(OPTIONAL_TABLES) {
            let Some(rows) = self.tables.get(table) else {
                continue;
            };
            if rows.is_empty() {
                continue;
            }
            // Table names come from the allowlist and column names come from
            // the local schema, never from the serialized snapshot.
            let query = tx.prepare(&format!("SELECT * FROM {table} LIMIT 0"))?;
            let columns = query.column_names();
            let values = columns
                .iter()
                .map(|column| {
                    if *column == "run" {
                        "?1".into()
                    } else {
                        format!("json_extract(value,'$.{column}')")
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            tx.execute(
                &format!(
                    "INSERT INTO {table} ({}) SELECT {values} FROM json_each(?2)",
                    columns.join(",")
                ),
                params![run, serde_json::to_string(rows)?],
            )?;
        }
        Ok(())
    }
}

pub(crate) fn previous(
    tx: &Transaction<'_>,
    run: &str,
    key: &str,
) -> anyhow::Result<Option<(Watermarks, Value)>> {
    let saved: Option<String> = tx
        .query_row(
            "SELECT receipt FROM scenario_run_snapshots WHERE run=?1 AND idempotency_key=?2",
            params![run, key],
            |row| row.get(0),
        )
        .optional()?;
    saved
        .map(|raw| Ok((serde_json::from_str(&raw)?, serde_json::from_str(&raw)?)))
        .transpose()
}

pub(crate) fn save(
    tx: &Transaction<'_>,
    run: &str,
    key: &str,
    watermarks: &Watermarks,
    fingerprint: &str,
    mut payload: Value,
) -> anyhow::Result<Value> {
    let id: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
    let mut receipt = serde_json::to_value(watermarks)?;
    receipt["ok"] = true.into();
    receipt["run_id"] = run.into();
    receipt["snapshot_id"] = Value::String(id.clone());
    receipt["scenario_fingerprint"] = fingerprint.into();
    payload["format_version"] = 1.into();
    payload["engine_version"] = env!("CARGO_PKG_VERSION").into();
    payload["watermarks"] = serde_json::to_value(watermarks)?;
    payload["scenario_fingerprint"] = fingerprint.into();
    let mut tables = BTreeMap::new();
    for &table in BUSINESS_TABLES.iter().chain(OPTIONAL_TABLES) {
        tables.insert(table, read_table(tx, run, table)?);
    }
    payload["tables"] = json!(tables);
    tx.execute(
        "INSERT INTO scenario_run_snapshots (id,run,idempotency_key,receipt,payload)
         VALUES (?1,?2,?3,?4,?5)",
        params![id, run, key, receipt.to_string(), payload.to_string()],
    )?;
    Ok(receipt)
}

/// Bind offline recovery to the same table set as the live snapshot format.
/// Hash one table at a time and order rows independently of SQLite query plans.
pub(crate) fn projection_digest(tx: &Transaction<'_>, run: &str) -> anyhow::Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for &table in BUSINESS_TABLES
        .iter()
        .chain(OPTIONAL_TABLES)
        .chain(["scenario_run_settings"].iter())
    {
        let mut hashes = read_table(tx, run, table)?
            .into_iter()
            .map(|value| Sha256::digest(value.to_string().as_bytes()))
            .collect::<Vec<_>>();
        hashes.sort_unstable();
        hash.update(table.as_bytes());
        hash.update((hashes.len() as u64).to_le_bytes());
        for row in hashes {
            hash.update(row);
        }
    }
    Ok(hash.finalize().to_vec())
}

fn read_table(tx: &Transaction<'_>, run: &str, table: &str) -> anyhow::Result<Vec<Value>> {
    // Table names are supplied exclusively by the format's fixed allowlist.
    let mut query = tx.prepare(&format!("SELECT * FROM {table} WHERE run=?1"))?;
    let columns: Vec<_> = query
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut rows = query.query([run])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let mut fields = serde_json::Map::new();
        for (index, column) in columns
            .iter()
            .enumerate()
            .filter(|(_, column)| *column != "run")
        {
            let value = match row.get_ref(index)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => value.into(),
                ValueRef::Real(value) => {
                    Value::Number(Number::from_f64(value).context("non-finite snapshot value")?)
                }
                ValueRef::Text(value) => std::str::from_utf8(value)?.into(),
                ValueRef::Blob(_) => {
                    anyhow::bail!("unsupported snapshot value in {table}.{column}")
                }
            };
            fields.insert(column.clone(), value);
        }
        result.push(Value::Object(fields));
    }
    result.sort_by_cached_key(Value::to_string);
    Ok(result)
}
