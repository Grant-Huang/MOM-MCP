//! `evidence_pack@1`: read a list of named queries once, check them, keep the result in memory,
//! and hand it back by number. The wire format is defined in AgentPod's docs/EVIDENCE_PACK.md.
//!
//! This module never changes a business value and never touches the run. It only calls the
//! `world.query` operations the card already offers, through the function it is given.
pub mod alignment;

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use rmcp::model::{Tool, ToolAnnotations};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const PREPARE: &str = "world.prepare_evidence";
pub const READ: &str = "world.read_evidence";
const CONTRACT: &str = "evidence_pack@1";

const TTL: Duration = Duration::from_secs(60 * 60);
/// Packs held at once. With `MAX_PACK_BYTES` this bounds the memory used for evidence.
const MAX_PACKS: usize = 16;
const MAX_PACK_BYTES: usize = 4 * 1024 * 1024;
const MAX_ITEMS: usize = 12;
/// Source pages read for one item before it is reported as truncated.
const MAX_SOURCE_PAGES: usize = 50;
const SOURCE_PAGE_ROWS: usize = 100;
const MAX_PAGE_ROWS: usize = 500;
const DEFAULT_PAGE_ROWS: usize = 200;
/// Leaves room for the envelope under the protocol's 262144 character limit.
const MAX_PAGE_BYTES: usize = 240 * 1024;

/// Unknown values listed per column. Enough to start a mapping without filling the reply.
const MAX_REPORTED_VALUES: usize = 20;

/// How one named query is collected. Add an entry only after its paging, coverage and
/// missing-value rules have been checked against the operation itself.
struct Reader {
    operation: &'static str,
    /// The single paged list in `data`.
    collection: &'static str,
    /// `(parameter, field)` pairs copied from one page into the request for the next. The first
    /// pair is the page position, and a null there ends the list. The rest pin the snapshot.
    paging: &'static [(&'static str, &'static str)],
    /// Moves with every commit even when the rows do not, so it stays out of the digest.
    volatile: &'static [&'static str],
    /// True when an empty list proves there is nothing, not just that nothing was found.
    empty_is_proof: bool,
    /// True for a row that stands for a stretch the source has no evidence for.
    gap: fn(&Value) -> bool,
    /// Path to report and the test for a row that lacks this value.
    missing: &'static [(&'static str, fn(&Value) -> bool)],
    /// The coded column and the codes this mapping version knows.
    codes: (&'static str, &'static [&'static str]),
    /// A table the customer exported. Its cleaning and unmatched numbers come with the data.
    customer_file: bool,
    /// Columns whose meaning a person has to confirm for the customer before they carry a metric.
    key_fields: &'static [&'static str],
}

const READERS: &[Reader] = &[
    Reader {
        operation: "mes.equipment.read_state_intervals",
        collection: "items",
        paging: &[("cursor", "next_cursor")],
        volatile: &["snapshot_time", "event_cursor"],
        empty_is_proof: false,
        gap: |row| !row["gap_reason"].is_null(),
        missing: &[("items.reason", |row| row["reason_missing"] == true)],
        codes: (
            "state",
            &[
                "running",
                "idle",
                "starved",
                "blocked",
                "fault",
                "repair",
                "changeover",
                "planned_stop",
            ],
        ),
        customer_file: false,
        key_fields: &["items.state"],
    },
    Reader {
        operation: "mes.planning.read_orders",
        collection: "items",
        paging: OFFSET_PAGING,
        volatile: &["snapshot_time", "business_cursor"],
        // The ledger holds every order of the site up to the committed minute.
        empty_is_proof: true,
        gap: |_| false,
        missing: &[
            ("items.due_at", |row| row["outcome"] == "missing_due"),
            ("items.qualified_at", |row| {
                row["outcome"] == "completion_time_unknown"
            }),
        ],
        codes: (
            "outcome",
            &[
                "cancelled",
                "missing_due",
                "on_time",
                "completed_late",
                "not_qualified",
                "completion_time_unknown",
                "overdue_open",
                "due_now",
                "not_due",
            ],
        ),
        customer_file: false,
        key_fields: &["items.outcome"],
    },
    Reader {
        operation: "mes.warehouse.read_inventory_window",
        collection: "items",
        paging: OFFSET_PAGING,
        volatile: &["snapshot_time", "business_cursor"],
        empty_is_proof: false,
        // Undated or incomplete movements leave the balances empty instead of zero.
        gap: |row| row["window"]["opening"].is_null() || row["window"]["closing"].is_null(),
        missing: &[],
        codes: ("", &[]),
        customer_file: false,
        key_fields: &["items.window.issued", "items.window.closing"],
    },
];

/// The person who imported a customer file described its columns, so there is no key field to confirm.
/// The files are fixed for the life of the process, which is why leaking the few names is fine.
fn customer_file_reader(operation: String) -> &'static Reader {
    Box::leak(Box::new(Reader {
        operation: operation.leak(),
        collection: "items",
        paging: &[("offset", "next_offset")],
        volatile: &[],
        // The table shows what was exported, not everything that happened.
        empty_is_proof: false,
        gap: |_| false,
        missing: &[],
        codes: ("", &[]),
        customer_file: true,
        key_fields: &[],
    }))
}

const OFFSET_PAGING: &[(&str, &str)] = &[
    ("offset", "next_offset"),
    ("at_business_cursor", "business_cursor"),
    ("at_snapshot_time", "snapshot_time"),
];

pub fn fail(code: &str, message: &str) -> Value {
    json!({"ok":false,"protocol_version":1,"code":code,"message":message})
}

fn expired() -> Value {
    // One answer for unknown, expired, restarted and revoked, so nobody can probe for packs.
    fail("EVIDENCE_EXPIRED", "The evidence is not available")
}

fn offers(card: &Value, operation: &str) -> bool {
    card["operations"].as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry["id"] == operation && entry["kind"] == "query" && entry["status"] == "enabled"
        })
    })
}

pub fn tools() -> [Tool; 2] {
    let tool = |name: &'static str, description: &'static str, schema: Value| {
        let mut tool = Tool::new(name, description, schema.as_object().unwrap().clone());
        tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
        tool
    };
    [
        tool(
            PREPARE,
            "Read a list of named queries once, check them and keep the result in memory for later reads.",
            json!({"type":"object","additionalProperties":false,"required":["items"],"properties":{
                "items":{"type":"array","minItems":1,"maxItems":MAX_ITEMS,"items":{
                    "type":"object","additionalProperties":false,
                    "required":["key","operation","arguments"],"properties":{
                        "key":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,40}$"},
                        "operation":{"type":"string","maxLength":120},
                        "arguments":{"type":"object"}}}}}}),
        ),
        tool(
            READ,
            "Read prepared evidence by number. Without a path it returns everything except the lists.",
            json!({"type":"object","additionalProperties":false,
                "required":["pack_id","evidence_id"],"properties":{
                    "pack_id":{"type":"string","minLength":1,"maxLength":64},
                    "evidence_id":{"type":"string","minLength":1,"maxLength":16},
                    "path":{"type":"string","minLength":1,"maxLength":120},
                    "offset":{"type":"integer","minimum":0},
                    "limit":{"type":"integer","minimum":1,"maximum":MAX_PAGE_ROWS}}}),
        ),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareRequest {
    items: Vec<RequestItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestItem {
    key: String,
    operation: String,
    arguments: Map<String, Value>,
}

impl PrepareRequest {
    fn parse(arguments: Map<String, Value>) -> Option<Self> {
        let request: Self = serde_json::from_value(Value::Object(arguments)).ok()?;
        let mut keys = BTreeSet::new();
        let valid = (1..=MAX_ITEMS).contains(&request.items.len())
            && request.items.iter().all(|item| {
                (1..=40).contains(&item.key.len())
                    && item
                        .key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    && keys.insert(item.key.as_str())
            });
        valid.then_some(request)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadRequest {
    pack_id: String,
    evidence_id: String,
    path: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

/// One prepared result. Never modified after it is stored.
struct Evidence {
    reader: &'static Reader,
    /// The original arguments, used to check that the operation is still allowed.
    arguments: Map<String, Value>,
    /// `data` without the list, its page cursor and the run's internal number.
    summary: Value,
    rows: Vec<Value>,
    digest: String,
}

struct Pack {
    card_revision: Value,
    expires: Instant,
    evidence: BTreeMap<String, Evidence>,
}

#[derive(Default)]
struct State {
    packs: BTreeMap<String, Arc<Pack>>,
    /// Packs being prepared. They count towards the limit before they are stored.
    preparing: usize,
}

/// Evidence for one binding. Lives and dies with the process; nothing is written to disk.
#[derive(Clone, Default)]
pub struct Store {
    state: Arc<Mutex<State>>,
    customer_files: Arc<Vec<&'static Reader>>,
}

/// Gives the place back if preparation fails or the caller disconnects half way.
struct Place<'a>(&'a Store);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.state().preparing -= 1;
    }
}

impl Store {
    /// Also accepts these customer file operations.
    pub fn new(customer_files: impl Iterator<Item = String>) -> Self {
        Self {
            customer_files: Arc::new(customer_files.map(customer_file_reader).collect()),
            ..Self::default()
        }
    }

    fn readers(&self) -> impl Iterator<Item = &'static Reader> {
        READERS.iter().chain(self.customer_files.iter().copied())
    }

    /// Declares the capability on a card. Only operations that are enabled on it are listed.
    pub fn declare(&self, card: &mut Value) {
        let operations: Vec<_> = self
            .readers()
            .map(|reader| reader.operation)
            .filter(|operation| offers(card, operation))
            .collect();
        card["evidence"] = json!({"contract":CONTRACT,"ttl_seconds":TTL.as_secs(),
            "max_items":MAX_ITEMS,"max_page_rows":MAX_PAGE_ROWS,"operations":operations});
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reserve(&self, now: Instant) -> Option<Place<'_>> {
        let mut state = self.state();
        state.packs.retain(|_, pack| pack.expires > now);
        // Refuse the new pack. Dropping an unexpired one would break a running analysis.
        (state.packs.len() + state.preparing < MAX_PACKS).then(|| {
            state.preparing += 1;
            Place(self)
        })
    }

    fn find(&self, id: &str, now: Instant) -> Option<Arc<Pack>> {
        let mut state = self.state();
        state.packs.retain(|_, pack| pack.expires > now);
        state.packs.get(id).cloned()
    }

    /// Runs the list. `query` performs one `world.query` call and returns its whole envelope.
    pub async fn prepare<Q, F, E>(
        &self,
        arguments: Map<String, Value>,
        card: &Value,
        records: &[alignment::Record],
        query: Q,
    ) -> Result<Value, E>
    where
        Q: Fn(&'static str, Map<String, Value>) -> F,
        F: Future<Output = Result<Value, E>>,
    {
        let Some(request) = PrepareRequest::parse(arguments) else {
            return Ok(fail("INVALID_ARGUMENT", "Invalid evidence list"));
        };
        let Some(place) = self.reserve(Instant::now()) else {
            return Ok(fail("EVIDENCE_LIMIT", "Too many evidence packs are held"));
        };
        let mut evidence = BTreeMap::new();
        let mut items = Vec::new();
        let mut bytes = 0;
        for (index, item) in request.items.into_iter().enumerate() {
            let reader = self
                .readers()
                .find(|reader| reader.operation == item.operation)
                .filter(|reader| offers(card, reader.operation));
            let collected = match reader {
                None => Err(refused("UNSUPPORTED_CAPABILITY")),
                Some(reader) => collect(reader, item.arguments, &mut bytes, &query).await?,
            };
            if bytes > MAX_PACK_BYTES {
                return Ok(fail("EVIDENCE_LIMIT", "The evidence pack is too large"));
            }
            match collected {
                Err(mut entry) => {
                    entry["key"] = json!(item.key);
                    items.push(entry);
                }
                Ok(mut found) => {
                    let id = format!("E{}", index + 1);
                    found.evidence.digest = digest(card, &found.evidence);
                    let mut entry = json!({"key":item.key,"evidence_id":id,
                        "operation":item.operation,"usable":found.usable,
                        "collections":[{"path":found.evidence.reader.collection,
                            "count":found.evidence.rows.len()}],
                        "cleaning":found.cleaning,"checks":found.checks,"digest":found.evidence.digest,
                        "mapping":{"version":card["source"]["mapping_version"],
                            "unmapped":found.unmapped},
                        "alignment":alignment::states(records, card, &item.operation,
                            found.evidence.reader.key_fields)});
                    for (name, value) in found.context {
                        entry[name] = value;
                    }
                    items.push(entry);
                    evidence.insert(id, found.evidence);
                }
            }
        }
        if items.iter().all(|item| item["code"] == "WORLD_UNAVAILABLE") {
            return Ok(fail("WORLD_UNAVAILABLE", "The source is unavailable"));
        }
        let Some(id) = new_id() else {
            return Ok(fail("WORLD_UNAVAILABLE", "The evidence cannot be stored"));
        };
        let created = std::time::SystemTime::now();
        let response = json!({"ok":true,"protocol_version":1,"pack_id":id,
            "created_at":rfc3339(created),"expires_at":rfc3339(created + TTL),
            "source":{"system":card["source"]["system"],"instance":card["source"]["instance"],
                "card_revision":card["card_revision"]},
            "items":items});
        let pack = Pack {
            card_revision: card["card_revision"].clone(),
            expires: Instant::now() + TTL,
            evidence,
        };
        self.state().packs.insert(id, Arc::new(pack));
        drop(place);
        Ok(response)
    }

    /// Reads one piece back. The operation is called again first, so evidence never outlives
    /// the permission or the source it came from.
    pub async fn read<Q, F, E>(
        &self,
        arguments: Map<String, Value>,
        card: &Value,
        query: Q,
    ) -> Result<Value, E>
    where
        Q: Fn(&'static str, Map<String, Value>) -> F,
        F: Future<Output = Result<Value, E>>,
    {
        let Ok(request) = serde_json::from_value::<ReadRequest>(Value::Object(arguments)) else {
            return Ok(fail("INVALID_ARGUMENT", "Invalid evidence read"));
        };
        let limit = request.limit.unwrap_or(DEFAULT_PAGE_ROWS);
        if !(1..=MAX_PAGE_ROWS).contains(&limit)
            || (request.path.is_none() && (request.offset.is_some() || request.limit.is_some()))
        {
            return Ok(fail("INVALID_ARGUMENT", "Invalid evidence read"));
        }
        let Some(pack) = self.find(&request.pack_id, Instant::now()) else {
            return Ok(expired());
        };
        let Some(evidence) = pack.evidence.get(&request.evidence_id) else {
            return Ok(expired());
        };
        let reader = evidence.reader;
        let mut still_open =
            pack.card_revision == card["card_revision"] && offers(card, reader.operation);
        if still_open {
            let mut probe = evidence.arguments.clone();
            probe.insert("limit".into(), json!(1));
            let answer = query(reader.operation, probe).await?;
            if answer["code"] == "WORLD_UNAVAILABLE" {
                // Possibly a short outage: report it and keep the pack.
                return Ok(fail("WORLD_UNAVAILABLE", "The source is unavailable"));
            }
            still_open = answer["ok"] == true;
        }
        if !still_open {
            self.state().packs.remove(&request.pack_id);
            return Ok(expired());
        }
        let mut response = json!({"ok":true,"protocol_version":1,
            "evidence_id":request.evidence_id,"digest":evidence.digest});
        let Some(path) = request.path else {
            response["data"] = evidence.summary.clone();
            return Ok(response);
        };
        let offset = request.offset.unwrap_or(0);
        if path != reader.collection || offset > evidence.rows.len() {
            return Ok(fail("INVALID_ARGUMENT", "Unknown evidence path or offset"));
        }
        let mut size = 0;
        let mut rows = Vec::new();
        for row in evidence.rows[offset..].iter().take(limit) {
            size += row.to_string().len();
            // Always return at least one row, or the caller could never move on.
            if size > MAX_PAGE_BYTES && !rows.is_empty() {
                break;
            }
            rows.push(row.clone());
        }
        let next = offset + rows.len();
        response["path"] = json!(path);
        response["rows"] = json!(rows);
        response["total"] = json!(evidence.rows.len());
        response["next_offset"] = json!((next < evidence.rows.len()).then_some(next));
        Ok(response)
    }
}

struct Collected {
    evidence: Evidence,
    usable: &'static str,
    checks: Vec<Value>,
    /// Codes the mapping version does not know, kept as the source wrote them.
    unmapped: Vec<Value>,
    /// What was removed before the rows were published. Only customer files are cleaned.
    cleaning: Value,
    /// Time fields of the source answer, passed through unchanged.
    context: Vec<(&'static str, Value)>,
}

/// The entry of an item that was not read.
fn refused(code: &str) -> Value {
    json!({"usable":"no","code":code})
}

/// Reads every page of one query. The outer error is a transport failure; the inner one is the
/// entry to report for this item only.
async fn collect<Q, F, E>(
    reader: &'static Reader,
    arguments: Map<String, Value>,
    bytes: &mut usize,
    query: &Q,
) -> Result<Result<Collected, Value>, E>
where
    Q: Fn(&'static str, Map<String, Value>) -> F,
    F: Future<Output = Result<Value, E>>,
{
    // Paging belongs to the service here. Accepting it would silently return part of the data.
    let paged = |name: &str| reader.paging.iter().any(|(argument, _)| *argument == name);
    if arguments.keys().any(|name| name == "limit" || paged(name)) {
        return Ok(Err(refused("INVALID_ARGUMENT")));
    }
    let mut request = arguments.clone();
    request.insert("limit".into(), json!(SOURCE_PAGE_ROWS));
    let mut first: Option<Value> = None;
    let mut rows = Vec::new();
    let mut changed = false;
    let mut truncated = true;
    for _ in 0..MAX_SOURCE_PAGES {
        let mut page = query(reader.operation, request.clone()).await?;
        if page["ok"] != true {
            if first.is_some() && page["code"] == "INVALID_CURSOR" {
                // The source refuses to continue a list that has moved on since the first page.
                changed = true;
                break;
            }
            let code = page["code"].as_str().unwrap_or("INVALID_SOURCE_RESPONSE");
            let mut entry = refused(code);
            // Names the argument to correct. The source's own wording stays out.
            if code == "INVALID_ARGUMENT" && page["field"].is_string() {
                entry["field"] = page["field"].clone();
            }
            return Ok(Err(entry));
        }
        let Some(mut found) = page["data"]
            .get_mut(reader.collection)
            .and_then(|list| list.as_array_mut().map(std::mem::take))
        else {
            return Ok(Err(refused("INVALID_SOURCE_RESPONSE")));
        };
        *bytes += page["data"].to_string().len()
            + found.iter().map(|row| row.to_string().len()).sum::<usize>();
        rows.append(&mut found);
        let position = reader.paging[0].1;
        let last = page["data"][position].is_null();
        for (argument, field) in reader.paging {
            request.insert((*argument).into(), page["data"][*field].clone());
        }
        match &first {
            None => first = Some(page),
            Some(start) => changed |= token(start) != token(&page),
        }
        if last {
            truncated = false;
            break;
        }
        if *bytes > MAX_PACK_BYTES {
            break;
        }
    }
    let mut first = first.expect("at least one page was read");
    let (mut usable, mut checks, mut unmapped) = check(reader, &first, &rows, truncated, changed);
    let mut cleaning = json!([]);
    if reader.customer_file {
        cleaning = first["data"]["cleaning"].take();
        if let Value::Array(found) = first["data"]["unmapped"].take() {
            for entry in &found {
                let path = entry["field"].as_str().unwrap_or_default();
                let column = path.rsplit('.').next().unwrap_or_default();
                let values = entry["values"].as_array().map_or(&[][..], Vec::as_slice);
                let count = rows
                    .iter()
                    .filter(|row| values.contains(&row[column]))
                    .count();
                checks.push(
                    json!({"code":"UNMAPPED_VALUES","path":path,"count":count,"total":rows.len()}),
                );
                if usable == "yes" {
                    usable = "limited";
                }
            }
            unmapped = found
                .into_iter()
                .map(|mut entry| {
                    if let Some(values) = entry["values"].as_array_mut() {
                        values.truncate(MAX_REPORTED_VALUES);
                    }
                    entry
                })
                .collect();
        }
    }
    let context = ["as_of", "time_base", "time_context"]
        .into_iter()
        .filter_map(|name| Some((name, first.get(name)?.clone())))
        .collect();
    let mut summary = first["data"].take();
    if let Some(fields) = summary.as_object_mut() {
        for name in [
            reader.collection,
            reader.paging[0].1,
            "run_id",
            "ok",
            // Already moved into the entry for customer files; no other operation has them.
            "cleaning",
            "unmapped",
        ] {
            fields.remove(name);
        }
    }
    Ok(Ok(Collected {
        evidence: Evidence {
            reader,
            arguments,
            summary,
            rows,
            digest: String::new(),
        },
        usable,
        checks,
        cleaning,
        unmapped,
        context,
    }))
}

fn token(page: &Value) -> &Value {
    &page["time_context"]["coverage"]["consistency_token"]
}

fn check(
    reader: &Reader,
    first: &Value,
    rows: &[Value],
    truncated: bool,
    changed: bool,
) -> (&'static str, Vec<Value>, Vec<Value>) {
    let total = rows.len();
    let gaps = rows.iter().filter(|row| (reader.gap)(row)).count();
    let (column, known) = reader.codes;
    let foreign: Vec<&str> = rows
        .iter()
        .filter_map(|row| row[column].as_str())
        .filter(|code| !known.contains(code))
        .collect();
    let mut checks = Vec::new();
    if total == 0 {
        let proven = reader.empty_is_proof && !truncated && !changed;
        let code = if proven {
            "EMPTY_CONFIRMED"
        } else {
            "EMPTY_UNPROVEN"
        };
        checks.push(json!({"code":code,"path":reader.collection}));
    }
    if changed {
        checks.push(json!({"code":"SNAPSHOT_CHANGED","path":reader.collection}));
    }
    if truncated {
        checks.push(json!({"code":"TRUNCATED","path":reader.collection,"count":total}));
    }
    if gaps > 0 {
        checks.push(json!({"code":"PARTIAL_COVERAGE","path":reader.collection,
            "count":gaps,"total":total}));
    }
    for (path, lacks) in reader.missing {
        let missing = rows.iter().filter(|row| lacks(row)).count();
        if missing > 0 {
            checks.push(json!({"code":"MISSING_VALUES","path":path,
                "count":missing,"total":total}));
        }
    }
    let mut unmapped = Vec::new();
    if !foreign.is_empty() {
        let path = format!("{}.{column}", reader.collection);
        checks.push(json!({"code":"UNMAPPED_VALUES","path":path,
            "count":foreign.len(),"total":total}));
        let values: BTreeSet<&str> = foreign.into_iter().collect();
        let values: Vec<&str> = values.into_iter().take(MAX_REPORTED_VALUES).collect();
        unmapped.push(json!({"field":path,"values":values}));
    }
    if !first["time_base"].is_string() {
        checks.push(json!({"code":"TIME_BASIS_UNKNOWN"}));
    }
    // Nothing but gaps means there is no evidence at all, however many rows came back.
    let unproven = checks.iter().any(|check| check["code"] == "EMPTY_UNPROVEN");
    let usable = if unproven || changed || (total > 0 && gaps == total) {
        "no"
    } else if checks
        .iter()
        .all(|check| check["code"] == "EMPTY_CONFIRMED")
    {
        "yes"
    } else {
        "limited"
    };
    (usable, checks, unmapped)
}

/// Same source, query and rows give the same digest. Collection times are not part of it.
fn digest(card: &Value, evidence: &Evidence) -> String {
    let mut summary = evidence.summary.clone();
    if let Some(fields) = summary.as_object_mut() {
        for name in evidence.reader.volatile {
            fields.remove(*name);
        }
    }
    // serde_json keeps object keys sorted here, so the text is stable.
    let material = json!([
        CONTRACT,
        card["source"]["instance"],
        card["source"]["mapping_version"],
        evidence.reader.operation,
        evidence.arguments,
        summary,
        evidence.rows
    ]);
    let hex: String = Sha256::digest(material.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn new_id() -> Option<String> {
    // SQLite is already linked and seeds its generator from the operating system.
    rusqlite::Connection::open_in_memory()
        .and_then(|db| db.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0)))
        .ok()
}

fn rfc3339(time: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::convert::Infallible;

    const OPERATION: &str = "mes.equipment.read_state_intervals";
    const ORDERS: &str = "mes.planning.read_orders";

    fn card() -> Value {
        json!({"card_revision":"r1","binding":{"id":"line-A"},"source":{"system":"mom-mcp","instance":"line-A",
            "mapping_version":"v1"},
            "operations":[{"id":OPERATION,"kind":"query","status":"enabled"},
                {"id":ORDERS,"kind":"query","status":"enabled"}]})
    }

    fn row(start: usize) -> Value {
        json!({"equipment_id":"M1","state":"running","start_at":start,"reason_missing":false})
    }

    /// A paged source. `moving` changes the consistency token on every page.
    struct Source {
        rows: RefCell<Vec<Value>>,
        moving: bool,
        failure: Cell<Option<&'static str>>,
        calls: Cell<usize>,
    }

    impl Source {
        fn new(rows: Vec<Value>) -> Self {
            Self {
                rows: RefCell::new(rows),
                moving: false,
                failure: Cell::new(None),
                calls: Cell::new(0),
            }
        }

        async fn query(&self, arguments: Map<String, Value>) -> Result<Value, Infallible> {
            self.calls.set(self.calls.get() + 1);
            if let Some(code) = self.failure.get() {
                let mut refusal = fail(code, "x");
                if code == "INVALID_ARGUMENT" {
                    refusal["field"] = json!("to_minute");
                }
                return Ok(refusal);
            }
            let rows = self.rows.borrow();
            let start = arguments.get("cursor").map_or(0, |cursor| {
                cursor.as_str().unwrap().parse::<usize>().unwrap()
            });
            let end = rows
                .len()
                .min(start + arguments["limit"].as_u64().unwrap() as usize);
            let token = if self.moving { start } else { 0 };
            Ok(json!({"ok":true,"time_base":"rfc3339","as_of":"minute 9",
                "time_context":{"captured_at":self.calls.get(),
                    "coverage":{"consistency_token":token.to_string()}},
                "data":{"run_id":"secret","snapshot_time":self.calls.get(),"from":0,
                    "next_cursor":(end < rows.len()).then(|| end.to_string()),
                    "items":rows[start..end]}}))
        }
    }

    async fn prepare(store: &Store, source: &Source, items: Value) -> Value {
        let arguments = json!({"items":items}).as_object().unwrap().clone();
        store
            .prepare(arguments, &card(), &[], |_, args| source.query(args))
            .await
            .unwrap()
    }

    async fn read(store: &Store, source: &Source, card: &Value, arguments: Value) -> Value {
        let arguments = arguments.as_object().unwrap().clone();
        store
            .read(arguments, card, |_, args| source.query(args))
            .await
            .unwrap()
    }

    fn one(arguments: Value) -> Value {
        json!([{"key":"stops","operation":OPERATION,"arguments":arguments}])
    }

    #[tokio::test]
    async fn reads_all_source_pages_and_returns_them_by_number() {
        let store = Store::default();
        let source = Source::new((0..250).map(row).collect());
        let pack = prepare(&store, &source, one(json!({"from":0}))).await;
        let item = &pack["items"][0];
        assert_eq!(item["usable"], "yes", "{pack}");
        assert_eq!(item["checks"], json!([]));
        assert_eq!(item["collections"], json!([{"path":"items","count":250}]));
        assert_eq!(source.calls.get(), 3);
        assert!(!pack.to_string().contains("secret"));

        let mut offset = json!(0);
        let mut seen = Vec::new();
        while !offset.is_null() {
            let page = read(
                &store,
                &source,
                &card(),
                json!({"pack_id":pack["pack_id"],
                "evidence_id":"E1","path":"items","offset":offset,"limit":100}),
            )
            .await;
            assert_eq!(page["digest"], item["digest"]);
            assert_eq!(page["total"], 250);
            seen.extend(page["rows"].as_array().unwrap().clone());
            offset = page["next_offset"].clone();
        }
        assert_eq!(seen, *source.rows.borrow());
        let summary = read(
            &store,
            &source,
            &card(),
            json!({"pack_id":pack["pack_id"],"evidence_id":"E1"}),
        )
        .await;
        assert_eq!(summary["data"]["from"], 0);
        assert!(summary["data"].get("items").is_none());
        assert!(!summary.to_string().contains("secret"));
    }

    #[tokio::test]
    async fn digest_follows_the_data_and_not_the_collection_time() {
        let store = Store::default();
        let source = Source::new(vec![row(1)]);
        let digest = async |arguments| {
            prepare(&store, &source, one(arguments)).await["items"][0]["digest"].clone()
        };
        let first = digest(json!({})).await;
        assert_eq!(digest(json!({})).await, first);
        assert_ne!(digest(json!({"equipment_id":"M1"})).await, first);
        source.rows.borrow_mut().push(row(2));
        assert_ne!(digest(json!({})).await, first);
    }

    #[tokio::test]
    async fn one_failed_item_leaves_the_others_usable() {
        let store = Store::default();
        let source = Source::new(vec![row(1)]);
        let items = json!([
            {"key":"a","operation":OPERATION,"arguments":{}},
            {"key":"b","operation":"mes.equipment.unknown","arguments":{}},
            {"key":"c","operation":OPERATION,"arguments":{"cursor":"0"}},
        ]);
        let pack = prepare(&store, &source, items).await;
        assert_eq!(pack["items"][0]["usable"], "yes");
        assert_eq!(
            pack["items"][1],
            json!({"key":"b","usable":"no","code":"UNSUPPORTED_CAPABILITY"})
        );
        assert_eq!(pack["items"][2]["code"], "INVALID_ARGUMENT");
        // The source names the argument it refused; its own wording is not passed on.
        source.failure.set(Some("INVALID_ARGUMENT"));
        assert_eq!(
            prepare(&store, &source, one(json!({}))).await["items"][0],
            json!({"key":"stops","usable":"no","code":"INVALID_ARGUMENT","field":"to_minute"})
        );
        source.failure.set(Some("WORLD_UNAVAILABLE"));
        let down = prepare(&store, &source, one(json!({}))).await;
        assert_eq!(down["code"], "WORLD_UNAVAILABLE");
        for bad in [
            json!([]),
            json!([{"key":"a b","operation":OPERATION,"arguments":{}}]),
            json!([{"key":"a","operation":OPERATION,"arguments":{}},
                {"key":"a","operation":OPERATION,"arguments":{}}]),
            json!([{"key":"a","operation":OPERATION,"arguments":{},"question":"why"}]),
        ] {
            assert_eq!(
                prepare(&store, &source, bad).await["code"],
                "INVALID_ARGUMENT"
            );
        }
    }

    #[tokio::test]
    async fn checks_report_gaps_missing_reasons_and_changing_pages() {
        let store = Store::default();
        let gap =
            json!({"equipment_id":"M1","start_at":0,"gap_reason":"STATE_EVIDENCE_UNAVAILABLE"});
        let mut unexplained = row(3);
        unexplained["reason_missing"] = json!(true);
        let mixed = Source::new(vec![gap.clone(), row(1), unexplained]);
        let item = prepare(&store, &mixed, one(json!({}))).await["items"][0].clone();
        assert_eq!(item["usable"], "limited");
        assert_eq!(
            item["checks"],
            json!([{"code":"PARTIAL_COVERAGE","path":"items","count":1,"total":3},
                {"code":"MISSING_VALUES","path":"items.reason","count":1,"total":3}])
        );
        for (rows, code) in [(vec![], "EMPTY_UNPROVEN"), (vec![gap], "PARTIAL_COVERAGE")] {
            let item =
                prepare(&store, &Source::new(rows), one(json!({}))).await["items"][0].clone();
            assert_eq!(item["usable"], "no", "{item}");
            assert_eq!(item["checks"][0]["code"], code);
        }
        let mut moving = Source::new((0..150).map(row).collect());
        moving.moving = true;
        let item = prepare(&store, &moving, one(json!({}))).await["items"][0].clone();
        assert_eq!(item["usable"], "no");
        assert_eq!(item["checks"][0]["code"], "SNAPSHOT_CHANGED");
        let long = Source::new(
            (0..MAX_SOURCE_PAGES * SOURCE_PAGE_ROWS + 1)
                .map(row)
                .collect(),
        );
        let item = prepare(&store, &long, one(json!({}))).await["items"][0].clone();
        assert_eq!(item["usable"], "limited");
        assert_eq!(item["checks"][0]["code"], "TRUNCATED");
    }

    #[tokio::test]
    async fn evidence_ends_with_time_permission_and_card() {
        let store = Store::default();
        let source = Source::new(vec![row(1)]);
        let pack = prepare(&store, &source, one(json!({}))).await;
        let request = json!({"pack_id":pack["pack_id"],"evidence_id":"E1"});
        let id = pack["pack_id"].as_str().unwrap();

        // An outage keeps the pack; a refusal removes it.
        source.failure.set(Some("WORLD_UNAVAILABLE"));
        let down = read(&store, &source, &card(), request.clone()).await;
        assert_eq!(down["code"], "WORLD_UNAVAILABLE");
        source.failure.set(None);
        assert_eq!(
            read(&store, &source, &card(), request.clone()).await["ok"],
            true
        );
        source.failure.set(Some("NOT_VISIBLE"));
        let refused = read(&store, &source, &card(), request.clone()).await;
        assert_eq!(refused["code"], "EVIDENCE_EXPIRED");
        source.failure.set(None);
        let gone = read(&store, &source, &card(), request).await;
        let unknown = read(
            &store,
            &source,
            &card(),
            json!({"pack_id":"none","evidence_id":"E1"}),
        )
        .await;
        assert_eq!(gone, unknown);
        assert!(store.find(id, Instant::now()).is_none());

        let pack = prepare(&store, &source, one(json!({}))).await;
        let id = pack["pack_id"].as_str().unwrap();
        let mut revised = card();
        revised["card_revision"] = json!("r2");
        let stale = read(
            &store,
            &source,
            &revised,
            json!({"pack_id":id,"evidence_id":"E1"}),
        )
        .await;
        assert_eq!(stale["code"], "EVIDENCE_EXPIRED");

        let pack = prepare(&store, &source, one(json!({}))).await;
        let id = pack["pack_id"].as_str().unwrap();
        assert!(store.find(id, Instant::now()).is_some());
        assert!(store.find(id, Instant::now() + TTL).is_none());
    }

    #[tokio::test]
    async fn a_full_store_refuses_new_packs_and_keeps_old_ones() {
        let store = Store::default();
        let source = Source::new(vec![row(1)]);
        let first = prepare(&store, &source, one(json!({}))).await;
        for _ in 1..MAX_PACKS {
            assert_eq!(prepare(&store, &source, one(json!({}))).await["ok"], true);
        }
        let refused = prepare(&store, &source, one(json!({}))).await;
        assert_eq!(refused["code"], "EVIDENCE_LIMIT");
        assert!(
            store
                .find(first["pack_id"].as_str().unwrap(), Instant::now())
                .is_some()
        );
        assert_eq!(store.state().preparing, 0);

        let large = Source::new(vec![json!({"text":"x".repeat(MAX_PACK_BYTES)})]);
        let refused = prepare(&Store::default(), &large, one(json!({}))).await;
        assert_eq!(refused["code"], "EVIDENCE_LIMIT");
    }

    #[tokio::test]
    async fn offset_pages_are_pinned_to_the_first_page() {
        let store = Store::default();
        let requests = RefCell::new(Vec::new());
        let moved = Cell::new(false);
        let answer = async |arguments: Map<String, Value>| -> Result<Value, Infallible> {
            let second = arguments.contains_key("offset");
            requests.borrow_mut().push(Value::Object(arguments));
            if second && moved.get() {
                return Ok(fail("INVALID_CURSOR", "offset"));
            }
            let order = if second { "B" } else { "A" };
            Ok(json!({"ok":true,"time_base":"rfc3339","data":{
                "business_cursor":7,"snapshot_time":9,
                "next_offset":if second { Value::Null } else { json!(1) },
                "items":[{"work_order":order,"outcome":if second { "paused" } else { "missing_due" }}]}}))
        };
        let items = json!({"items":[{"key":"o","operation":ORDERS,"arguments":{}}]});
        let items = items.as_object().unwrap();
        let pack = store
            .prepare(items.clone(), &card(), &[], |_, args| answer(args))
            .await
            .unwrap();
        assert_eq!(
            requests.borrow()[1],
            json!({"limit":100,"offset":1,"at_business_cursor":7,"at_snapshot_time":9})
        );
        let item = &pack["items"][0];
        assert_eq!(item["usable"], "limited");
        assert_eq!(
            item["checks"],
            json!([{"code":"MISSING_VALUES","path":"items.due_at","count":1,"total":2},
                {"code":"UNMAPPED_VALUES","path":"items.outcome","count":1,"total":2}])
        );
        assert_eq!(
            item["mapping"],
            json!({"version":"v1","unmapped":[{"field":"items.outcome","values":["paused"]}]})
        );
        assert_eq!(
            item["alignment"],
            json!([{"field":"items.outcome","status":"unconfirmed"}])
        );

        // The source moved between pages: half a list must not pass as evidence.
        moved.set(true);
        let pack = store
            .prepare(items.clone(), &card(), &[], |_, args| answer(args))
            .await
            .unwrap();
        assert_eq!(pack["items"][0]["usable"], "no");
        assert_eq!(pack["items"][0]["checks"][0]["code"], "SNAPSHOT_CHANGED");
    }

    #[tokio::test]
    async fn an_empty_order_list_is_a_fact_and_an_empty_state_list_is_not() {
        let store = Store::default();
        for (operation, usable, code) in [
            (ORDERS, "yes", "EMPTY_CONFIRMED"),
            (OPERATION, "no", "EMPTY_UNPROVEN"),
        ] {
            let items = json!([{"key":"x","operation":operation,"arguments":{}}]);
            let pack = prepare(&store, &Source::new(vec![]), items).await;
            assert_eq!(pack["items"][0]["usable"], usable, "{pack}");
            assert_eq!(pack["items"][0]["checks"][0]["code"], code);
        }
    }
}
