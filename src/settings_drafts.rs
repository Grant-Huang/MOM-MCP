use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    items::{UNITS, valid_item_number_prefix},
    settings::Site,
    settings_structure::{self, Assignments},
    settings_versions,
};

pub(crate) const CREATE: &str = "create_mes_settings_draft";
pub(crate) const IMPORT: &str = "import_mes_settings_template";
const TEMPLATE_FORMAT_VERSION: u64 = 1;
pub(crate) const VALIDATE: &str = "validate_mes_settings_draft";
pub(crate) const PREVIEW: &str = "preview_mes_settings_draft";
const MAX_UNIT_LENGTH: usize = 16;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Center {
    pub(crate) work_center: String,
    pub(crate) active: bool,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Shift {
    pub(crate) shift_id: String,
    pub(crate) work_center: String,
    pub(crate) start_local: String,
    pub(crate) end_local: String,
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Draft {
    draft_id: String,
    base_version: u64,
    idempotency_key: String,
    work_centers: Vec<Center>,
    shifts: Vec<Shift>,
    #[serde(default, skip_serializing_if = "Assignments::is_empty")]
    workshop_assignments: Assignments,
    #[serde(
        default,
        deserialize_with = "setting_change",
        skip_serializing_if = "Option::is_none"
    )]
    default_item_unit: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "setting_change",
        skip_serializing_if = "Option::is_none"
    )]
    item_number_prefix: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "setting_change",
        skip_serializing_if = "Option::is_none"
    )]
    default_receipt_inspection: Option<Option<bool>>,
    #[serde(
        default,
        deserialize_with = "setting_change",
        skip_serializing_if = "Option::is_none"
    )]
    default_route_work_center: Option<Option<String>>,
}

fn setting_change<'de, D, T>(input: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    // The outer option distinguishes an omitted field from an explicit clear.
    Option::deserialize(input).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    draft_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateImport {
    draft_id: String,
    base_version: u64,
    idempotency_key: String,
    template: Template,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Template {
    format_version: u64,
    settings: Map<String, Value>,
}

pub(crate) struct Drafts {
    pub(crate) db: Connection,
}

pub(crate) fn schema(name: &str) -> Value {
    let text = json!({"type":"string","minLength":1,"maxLength":128});
    match name {
        CREATE => draft_schema(),
        IMPORT => {
            let mut settings = draft_schema();
            let mut metadata = Map::new();
            let fields = ["draft_id", "base_version", "idempotency_key"];
            let properties = settings["properties"].as_object_mut().unwrap();
            for field in fields {
                metadata.insert(field.to_owned(), properties.remove(field).unwrap());
            }
            settings["required"]
                .as_array_mut()
                .unwrap()
                .retain(|field| !fields.contains(&field.as_str().unwrap()));
            metadata.insert("template".to_owned(), json!({
                "type":"object","additionalProperties":false,"required":["format_version","settings"],
                "properties":{"format_version":{"type":"integer","const":TEMPLATE_FORMAT_VERSION},"settings":settings}
            }));
            json!({"type":"object","additionalProperties":false,"required":["draft_id","base_version","idempotency_key","template"],"properties":metadata})
        }
        _ => json!({"type":"object","additionalProperties":false,"required":["draft_id"],
            "properties":{"draft_id":text}}),
    }
}

fn draft_schema() -> Value {
    let text = json!({"type":"string","minLength":1,"maxLength":128});
    json!({"type":"object","additionalProperties":false,
    "required":["draft_id","base_version","idempotency_key","work_centers","shifts"],
    "properties":{"draft_id":text,"base_version":{"type":"integer","minimum":1},"idempotency_key":text,
        "work_centers":{"type":"array","minItems":1,"maxItems":50,"items":{
            "type":"object","additionalProperties":false,"required":["work_center","active"],
            "properties":{"work_center":text,"active":{"type":"boolean"}}}},
        "workshop_assignments":{"type":"object","maxProperties":50,
            "propertyNames":{"pattern":"^[A-Za-z0-9_-]{1,128}$"},
            "additionalProperties":{"anyOf":[{"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"},{"type":"null"}]}},
        "default_item_unit":{"description":format!("可用单位：{}", UNITS.join("、")),
            "anyOf":[{"type":"string","minLength":1,"maxLength":MAX_UNIT_LENGTH},{"type":"null"}]},
        "item_number_prefix":{"anyOf":[{"type":"string","pattern":"^[A-Z][A-Z0-9]{0,15}$"},{"type":"null"}]},
        "default_receipt_inspection":{"type":["boolean","null"]},
        "default_route_work_center":{"anyOf":[{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$"},{"type":"null"}]},
        "shifts":{"type":"array","maxItems":50,"items":{
            "type":"object","additionalProperties":false,"required":["shift_id","work_center","start_local","end_local"],
            "properties":{"shift_id":text,"work_center":text,"start_local":text,"end_local":text}}}
    }})
}

pub(crate) fn error(code: &str) -> Value {
    json!({"ok":false,"code":code})
}

impl Drafts {
    pub(crate) fn open(path: Option<&Path>, require_persistence: bool) -> anyhow::Result<Self> {
        let db = match path {
            Some(path) => Connection::open(path)?,
            None => Connection::open_in_memory()?,
        };
        if require_persistence {
            let file_backed = db.query_row(
                "SELECT length(CAST(file AS BLOB)) > 0 FROM pragma_database_list WHERE name = 'main'",
                [],
                |row| row.get::<_, bool>(0),
            )?;
            anyhow::ensure!(
                file_backed,
                "settings version tools require a file-backed database"
            );
        }
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS mes_settings_drafts (
                site_id TEXT NOT NULL,
                draft_id TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (site_id, draft_id),
                UNIQUE (site_id, idempotency_key)
            );",
        )?;
        settings_versions::init(&db)?;
        Ok(Self { db })
    }

    pub(crate) fn invoke(
        &mut self,
        name: &str,
        args: Map<String, Value>,
        site: Site,
        initial: &Value,
    ) -> anyhow::Result<Value> {
        if name == CREATE {
            return self.create(args, site.id(), initial);
        }

        if name == IMPORT {
            let Ok(import) = serde_json::from_value::<TemplateImport>(Value::Object(args)) else {
                return Ok(error("INVALID_ARGUMENT"));
            };
            if import.template.format_version != TEMPLATE_FORMAT_VERSION {
                return Ok(error("UNSUPPORTED_TEMPLATE_VERSION"));
            }
            let mut draft = import.template.settings;
            for (field, value) in [
                ("draft_id", json!(import.draft_id)),
                ("base_version", json!(import.base_version)),
                ("idempotency_key", json!(import.idempotency_key)),
            ] {
                if draft.insert(field.to_owned(), value).is_some() {
                    return Ok(error("INVALID_ARGUMENT"));
                }
            }
            return self.create(draft, site.id(), initial);
        }

        let Ok(lookup) = serde_json::from_value::<Lookup>(Value::Object(args)) else {
            return Ok(error("INVALID_ARGUMENT"));
        };
        if !identifier(&lookup.draft_id) {
            return Ok(error("INVALID_ARGUMENT"));
        }
        let Some(draft) = Draft::load(&self.db, site.id(), &lookup.draft_id)? else {
            return Ok(error("DRAFT_NOT_FOUND"));
        };
        if name == VALIDATE {
            let base_version = i64::try_from(draft.base_version)?;
            let stored_base =
                settings_versions::version_snapshot(&self.db, site.id(), base_version)?;
            let base = if base_version == 1 {
                stored_base.as_ref().unwrap_or(initial)
            } else {
                stored_base
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("missing settings draft base version"))?
            };
            let issues = draft.issues(site, draft.route_work_center(base));
            return Ok(
                json!({"ok":true,"draft_id":draft.draft_id,"valid":issues.is_empty(),"issues":issues}),
            );
        }
        let active = settings_versions::active(&self.db, site.id(), initial)?;
        let mut preview = draft.preview(site, &active)?;
        if preview["ok"] == true {
            preview["site_structure"] = settings_structure::structure(site, &preview["proposed"])?;
        }
        Ok(preview)
    }

    fn create(
        &mut self,
        args: Map<String, Value>,
        site: &str,
        initial: &Value,
    ) -> anyhow::Result<Value> {
        let Ok(draft) = serde_json::from_value::<Draft>(Value::Object(args)) else {
            return Ok(error("INVALID_ARGUMENT"));
        };
        if !draft.has_valid_input() {
            return Ok(error("INVALID_ARGUMENT"));
        }

        // Acquire the write lock before checking either key to serialize competing processes.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved = tx.query_row(
            "SELECT payload FROM mes_settings_drafts WHERE site_id = ?1 AND idempotency_key = ?2",
            params![site, draft.idempotency_key],
            |row| row.get::<_, String>(0),
        ).optional()?;
        if let Some(payload) = saved {
            let saved: Draft = serde_json::from_str(&payload)?;
            return Ok(if saved == draft {
                created(&saved)
            } else {
                error("IDEMPOTENCY_CONFLICT")
            });
        }
        let active = settings_versions::active(&tx, site, initial)?;
        if draft.base_version != active["active_version"] {
            return Ok(error("VERSION_CONFLICT"));
        }
        let inserted = tx.execute(
            "INSERT INTO mes_settings_drafts (site_id, draft_id, idempotency_key, payload)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT (site_id, draft_id) DO NOTHING",
            params![
                site,
                draft.draft_id,
                draft.idempotency_key,
                serde_json::to_string(&draft)?
            ],
        )?;
        if inserted == 0 {
            return Ok(error("DRAFT_ALREADY_EXISTS"));
        }
        tx.commit()?;
        Ok(created(&draft))
    }
}

impl Draft {
    pub(crate) fn load(db: &Connection, site: &str, id: &str) -> anyhow::Result<Option<Self>> {
        let payload = db
            .query_row(
                "SELECT payload FROM mes_settings_drafts WHERE site_id = ?1 AND draft_id = ?2",
                params![site, id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(payload
            .map(|payload| serde_json::from_str(&payload))
            .transpose()?)
    }

    pub(crate) fn preview(&self, site: Site, active: &Value) -> anyhow::Result<Value> {
        if self.base_version != active["active_version"] {
            return Ok(
                json!({"ok":false,"code":"VERSION_CONFLICT","base_version":self.base_version,
                "active_version":active["active_version"]}),
            );
        }
        let route_center = self.route_work_center(active);
        let issues = self.issues(site, route_center);
        if !issues.is_empty() {
            return Ok(json!({"ok":false,"code":"DRAFT_INVALID","issues":issues}));
        }
        let mut proposed = json!({"work_centers":self.work_centers,"shifts":self.shifts,"timezone":active["timezone"]});
        let mut assignments = settings_structure::assignments(active)?;
        assignments.retain(|center, _| {
            self.work_centers
                .iter()
                .any(|entry| entry.work_center == *center)
        });
        for (center, workshop) in &self.workshop_assignments {
            if workshop.as_deref() == settings_structure::default_workshop(site, center) {
                assignments.remove(center);
            } else {
                assignments.insert(center.clone(), workshop.clone());
            }
        }
        if !assignments.is_empty() {
            proposed["workshop_assignments"] = json!(assignments);
        }
        let default_unit = match &self.default_item_unit {
            Some(unit) => unit.as_deref(),
            None => active["default_item_unit"].as_str(),
        };
        if let Some(unit) = default_unit {
            proposed["default_item_unit"] = json!(unit);
        }
        let prefix = match &self.item_number_prefix {
            Some(prefix) => prefix.as_deref(),
            None => active["item_number_prefix"].as_str(),
        };
        if let Some(prefix) = prefix {
            proposed["item_number_prefix"] = json!(prefix);
        }
        if let Some(required) = self
            .default_receipt_inspection
            .unwrap_or_else(|| active["default_receipt_inspection"].as_bool())
        {
            proposed["default_receipt_inspection"] = json!(required);
        }
        if let Some(center) = route_center {
            proposed["default_route_work_center"] = json!(center);
        }
        let digest = Sha256::digest(
            json!({
                "site_id":active["site_id"],"base_version":self.base_version,"settings":proposed,
            })
            .to_string(),
        );
        let fingerprint: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let changed: Vec<_> = [
            "work_centers",
            "shifts",
            "workshop_assignments",
            "default_item_unit",
            "item_number_prefix",
            "default_receipt_inspection",
            "default_route_work_center",
        ]
        .into_iter()
        .filter(|field| active[field] != proposed[field])
        .collect();
        Ok(
            json!({"ok":true,"draft_id":self.draft_id,"base_version":self.base_version,
            "candidate_fingerprint":fingerprint,"changed":changed,"proposed":proposed,
            "activation_scope":"future_runs","existing_runs_affected":false}),
        )
    }

    fn route_work_center<'a>(&'a self, base: &'a Value) -> Option<&'a str> {
        match &self.default_route_work_center {
            Some(center) => center.as_deref(),
            None => base["default_route_work_center"].as_str(),
        }
    }

    fn has_valid_input(&self) -> bool {
        identifier(&self.draft_id)
            && nonblank(&self.idempotency_key, 128)
            && !self.work_centers.is_empty()
            && self.work_centers.len() <= 50
            && self.shifts.len() <= 50
            && self
                .item_number_prefix
                .as_ref()
                .and_then(Option::as_deref)
                .is_none_or(valid_item_number_prefix)
            && self
                .default_item_unit
                .as_ref()
                .and_then(Option::as_deref)
                .is_none_or(|unit| {
                    !unit.is_empty()
                        && unit.chars().take(MAX_UNIT_LENGTH + 1).count() <= MAX_UNIT_LENGTH
                })
            && self
                .default_route_work_center
                .as_ref()
                .and_then(Option::as_deref)
                .is_none_or(crate::scenario::identifier)
            && self.workshop_assignments.len() <= 50
            && self.workshop_assignments.iter().all(|(center, workshop)| {
                identifier(center) && workshop.as_deref().is_none_or(identifier)
            })
            && self
                .work_centers
                .iter()
                .all(|center| identifier(&center.work_center))
            && self.shifts.iter().all(|shift| {
                identifier(&shift.shift_id)
                    && identifier(&shift.work_center)
                    && shift.start_local.len() <= 16
                    && shift.end_local.len() <= 16
            })
    }

    fn issues(&self, site: Site, route_center: Option<&str>) -> Vec<Value> {
        let mut issues = Vec::new();
        if let Some(Some(unit)) = &self.default_item_unit
            && !UNITS.contains(&unit.as_str())
        {
            issues.push(
                json!({"code":"UNSUPPORTED_ITEM_UNIT","field":"default_item_unit","unit":unit}),
            );
        }
        let mut centers = BTreeMap::new();
        for center in &self.work_centers {
            if centers
                .insert(center.work_center.as_str(), center.active)
                .is_some()
            {
                issues
                    .push(json!({"code":"DUPLICATE_WORK_CENTER","work_center":center.work_center}));
            }
        }
        if let Some(center) = route_center
            && centers.get(center) != Some(&true)
        {
            issues.push(json!({"code":"WORK_CENTER_UNAVAILABLE","field":"default_route_work_center","work_center":center}));
        }
        for (center, workshop) in &self.workshop_assignments {
            if !centers.contains_key(center.as_str()) {
                issues.push(json!({"code":"WORK_CENTER_NOT_FOUND","work_center":center}));
            } else if let Some(workshop) = workshop
                && !settings_structure::contains_workshop(site, workshop)
            {
                issues.push(json!({"code":"WORKSHOP_NOT_FOUND","work_center":center,"workshop_id":workshop}));
            }
        }
        let mut shift_ids = BTreeSet::new();
        let mut intervals = BTreeMap::<&str, Vec<(u16, u16, &str)>>::new();
        for shift in &self.shifts {
            if !shift_ids.insert(&shift.shift_id) {
                issues.push(json!({"code":"DUPLICATE_SHIFT","shift_id":shift.shift_id}));
            }
            if centers.get(shift.work_center.as_str()) != Some(&true) {
                issues.push(json!({"code":"WORK_CENTER_UNAVAILABLE","shift_id":shift.shift_id}));
            }
            let Some((start, end)) = minute(&shift.start_local)
                .zip(minute(&shift.end_local))
                .filter(|(a, b)| a != b)
            else {
                issues.push(json!({"code":"INVALID_SHIFT_TIME","shift_id":shift.shift_id}));
                continue;
            };
            let ranges = if start < end {
                [(start, end), (0, 0)]
            } else {
                [(start, 1440), (0, end)]
            };
            let recorded = intervals.entry(&shift.work_center).or_default();
            for (start, end) in ranges.into_iter().filter(|(a, b)| a < b) {
                for &(previous_start, previous_end, previous_id) in recorded.iter() {
                    if start < previous_end && previous_start < end {
                        issues.push(json!({"code":"SHIFT_OVERLAP","shift_id":shift.shift_id,"conflicts_with":previous_id}));
                    }
                }
                recorded.push((start, end, &shift.shift_id));
            }
        }
        issues
    }
}

pub(crate) fn nonblank(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes
}

pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn minute(time: &str) -> Option<u16> {
    let (h, m) = time.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let (h, m) = (h.parse::<u16>().ok()?, m.parse::<u16>().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn created(draft: &Draft) -> Value {
    json!({"ok":true,"draft_id":draft.draft_id,"base_version":draft.base_version})
}
