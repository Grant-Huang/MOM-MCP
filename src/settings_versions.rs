use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    settings::Site,
    settings_drafts::{Draft, error, identifier},
};

pub(crate) const ACTIVATE: &str = "activate_mes_settings_draft";
pub(crate) const RESTORE: &str = "restore_mes_settings_version";
pub(crate) const AUDIT: &str = "list_mes_settings_changes";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activation {
    draft_id: String,
    candidate_fingerprint: String,
    idempotency_key: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    version: i64,
    expected_version: i64,
    idempotency_key: String,
    reason: String,
}

enum Change {
    Activate(Activation),
    Restore(Restore),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Audit {
    after: Option<i64>,
    limit: Option<u32>,
}

pub(crate) fn schema(name: &str) -> Value {
    let key = json!({"type":"string","minLength":1,"maxLength":128});
    let reason = json!({"type":"string","minLength":1,"maxLength":500});
    let version = json!({"type":"integer","minimum":1});
    match name {
        ACTIVATE => json!({"type":"object","additionalProperties":false,
            "required":["draft_id","candidate_fingerprint","idempotency_key","reason"],
            "properties":{"draft_id":key,"candidate_fingerprint":{"type":"string","pattern":"^[a-f0-9]{64}$"},
                "idempotency_key":key,"reason":reason}}),
        RESTORE => json!({"type":"object","additionalProperties":false,
            "required":["version","expected_version","idempotency_key","reason"],
            "properties":{"version":version,"expected_version":version,
                "idempotency_key":key,"reason":reason}}),
        _ => json!({"type":"object","additionalProperties":false,
            "properties":{"after":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100}}}),
    }
}

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS mes_settings_versions (
            site_id TEXT NOT NULL,
            version INTEGER NOT NULL,
            snapshot TEXT NOT NULL,
            idempotency_key TEXT,
            request TEXT,
            receipt TEXT,
            PRIMARY KEY (site_id, version),
            UNIQUE (site_id, idempotency_key)
        );",
    )
}

pub(crate) fn active(db: &Connection, site: &str, initial: &Value) -> anyhow::Result<Value> {
    let snapshot = db.query_row(
        "SELECT snapshot FROM mes_settings_versions WHERE site_id = ?1 ORDER BY version DESC LIMIT 1",
        [site],
        |row| row.get::<_, String>(0),
    ).optional()?;
    match snapshot {
        Some(snapshot) => Ok(serde_json::from_str(&snapshot)?),
        None => Ok(initial.clone()),
    }
}

pub(crate) fn version_snapshot(
    db: &Connection,
    site: &str,
    version: i64,
) -> anyhow::Result<Option<Value>> {
    let snapshot = db
        .query_row(
            "SELECT snapshot FROM mes_settings_versions WHERE site_id = ?1 AND version = ?2",
            params![site, version],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(snapshot
        .map(|snapshot| serde_json::from_str(&snapshot))
        .transpose()?)
}

pub(crate) fn versions(db: &Connection, site: &str) -> anyhow::Result<Vec<i64>> {
    let mut query = db.prepare(
        "SELECT version FROM mes_settings_versions WHERE site_id = ?1 AND version > 1 ORDER BY version DESC",
    )?;
    let mut versions = query
        .query_map([site], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    versions.push(1);
    Ok(versions)
}

pub(crate) fn freeze(path: &std::path::Path, snapshot: &Value) -> anyhow::Result<()> {
    let db = Connection::open(path)?;
    init(&db)?;
    db.execute(
        "INSERT INTO mes_settings_versions (site_id, version, snapshot) VALUES (?1, ?2, ?3)",
        params![
            snapshot["site_id"].as_str(),
            snapshot["active_version"].as_i64(),
            snapshot.to_string()
        ],
    )?;
    Ok(())
}

pub(crate) fn change(
    db: &mut Connection,
    name: &str,
    args: Map<String, Value>,
    scope: Site,
    initial: &Value,
    actor: &str,
) -> anyhow::Result<Value> {
    let site = scope.id();
    let args = Value::Object(args);
    let change = if name == ACTIVATE {
        let Ok(change) = Activation::deserialize(&args) else {
            return Ok(error("INVALID_ARGUMENT"));
        };
        if !identifier(&change.draft_id)
            || change.candidate_fingerprint.len() != 64
            || !change
                .candidate_fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Ok(error("INVALID_ARGUMENT"));
        }
        Change::Activate(change)
    } else {
        let Ok(change) = Restore::deserialize(&args) else {
            return Ok(error("INVALID_ARGUMENT"));
        };
        if change.version < 1 || change.expected_version < 1 {
            return Ok(error("INVALID_ARGUMENT"));
        }
        Change::Restore(change)
    };
    let (key, reason) = match &change {
        Change::Activate(change) => (&change.idempotency_key, &change.reason),
        Change::Restore(change) => (&change.idempotency_key, &change.reason),
    };
    if key.trim().is_empty()
        || key.chars().count() > 128
        || reason.trim().is_empty()
        || reason.chars().count() > 500
    {
        return Ok(error("INVALID_ARGUMENT"));
    }
    let request = json!({"tool":name,"actor":actor,"arguments":args}).to_string();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some((saved_request, receipt)) = tx.query_row(
        "SELECT request, receipt FROM mes_settings_versions WHERE site_id = ?1 AND idempotency_key = ?2",
        params![site, key],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    ).optional()? {
        return Ok(if saved_request == request {
            serde_json::from_str(&receipt)?
        } else {
            error("IDEMPOTENCY_CONFLICT")
        });
    }

    let current = active(&tx, site, initial)?;
    let previous = current["active_version"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("invalid settings version"))?;
    let version = previous
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("settings version exhausted"))?;
    let (mut snapshot, mut receipt) = match &change {
        Change::Activate(change) => {
            let Some(draft) = Draft::load(&tx, site, &change.draft_id)? else {
                return Ok(error("DRAFT_NOT_FOUND"));
            };
            let preview = draft.preview(scope, &current)?;
            if preview["ok"] != true {
                return Ok(preview);
            }
            if preview["candidate_fingerprint"] != change.candidate_fingerprint {
                return Ok(error("CANDIDATE_MISMATCH"));
            }
            (
                preview["proposed"].clone(),
                json!({"change":"activation","draft_id":change.draft_id}),
            )
        }
        Change::Restore(change) => {
            if previous != change.expected_version {
                return Ok(error("VERSION_CONFLICT"));
            }
            if change.version >= previous {
                return Ok(error("VERSION_NOT_HISTORICAL"));
            }
            let Some(snapshot) = version_snapshot(&tx, site, change.version)? else {
                return Ok(error("SETTINGS_VERSION_NOT_FOUND"));
            };
            (
                snapshot,
                json!({"change":"restore","restored_from_version":change.version}),
            )
        }
    };

    snapshot["ok"] = json!(true);
    snapshot["site_id"] = json!(site);
    snapshot["active_version"] = json!(version);
    receipt["ok"] = json!(true);
    receipt["site_id"] = json!(site);
    receipt["actor"] = json!(actor);
    receipt["reason"] = json!(reason);
    receipt["previous_version"] = json!(previous);
    receipt["active_version"] = json!(version);
    if previous == 1 {
        tx.execute(
            "INSERT INTO mes_settings_versions (site_id, version, snapshot) VALUES (?1, 1, ?2)",
            params![site, current.to_string()],
        )?;
    }
    tx.execute(
        "INSERT INTO mes_settings_versions (site_id, version, snapshot, idempotency_key, request, receipt)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![site, version, snapshot.to_string(), key, request, receipt.to_string()],
    )?;
    tx.commit()?;
    Ok(receipt)
}

pub(crate) fn list(db: &Connection, site: &str, args: Map<String, Value>) -> anyhow::Result<Value> {
    let Ok(query) = serde_json::from_value::<Audit>(Value::Object(args)) else {
        return Ok(error("INVALID_ARGUMENT"));
    };
    let after = query.after.unwrap_or(0);
    let limit = query.limit.unwrap_or(50);
    if after < 0 || !(1..=100).contains(&limit) {
        return Ok(error("INVALID_ARGUMENT"));
    }
    let mut statement = db.prepare(
        "SELECT receipt FROM mes_settings_versions WHERE site_id = ?1 AND version > ?2
         ORDER BY version LIMIT ?3",
    )?;
    let mut changes = Vec::new();
    let rows = statement.query_map(params![site, after.max(1), limit + 1], |row| {
        row.get::<_, String>(0)
    })?;
    for row in rows {
        changes.push(serde_json::from_str::<Value>(&row?)?);
    }
    let cursor = if changes.len() > limit as usize {
        changes.pop();
        changes
            .last()
            .map(|change| change["active_version"].clone())
    } else {
        None
    };
    Ok(json!({"ok":true,"site_id":site,"changes":changes,"next_cursor":cursor}))
}
