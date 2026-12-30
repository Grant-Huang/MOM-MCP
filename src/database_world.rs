//! Read-only World Protocol endpoint backed by a customer's database.
//!
//! The mapping decides what is published: an entity that is not mapped stays `not_connected`, one
//! whose structure nobody confirmed is `source_unavailable`. Queries are fixed; no SQL is accepted.
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{Arc, Mutex},
    time::{Duration, Instant as Clock},
};

use chrono::{DateTime, SecondsFormat, SubsecRound, TimeDelta, Utc};
use mom_database_connector::{
    ReadError,
    facts::{self, History, Quantities, STATE_CONFLICT, Segment, Status, UNMAPPED_STATE},
    mapping::{EQUIPMENT_STATES, EntityKind},
    records::{Coded, Equipment, Gaps, Instant, Source, TIME_LIMIT},
};
use mom_mcp::mes_world::{revise_card, source_time_context};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::world::{self, DESCRIBE, OBSERVE, SUBSCRIBE, fail};

mod route;

const QUERY: &str = "world.query";
const LIST: &str = "mes.equipment.list";
const OVERVIEW: &str = "mes.equipment.read_overview";
const INTERVALS: &str = "mes.equipment.read_state_intervals";
const OUTPUT: &str = "mes.production.read_output";
const MAX_RESPONSE_BYTES: usize = 240 * 1024;
const MAX_WINDOW: TimeDelta = TimeDelta::days(7);
const DEFAULT_WINDOW: TimeDelta = TimeDelta::days(1);
const MAX_BUCKETS: i64 = 500;
/// Reads at the same time on one customer database.
const CONCURRENCY: usize = 2;
/// How much longer than its limit a read may take before the caller gets an answer without it.
const GRACE: Duration = Duration::from_secs(3);
/// Failures in a row after which the database is left alone, and for how long.
const FAILURES: u32 = 3;
const PAUSE: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct DatabaseWorld(Arc<Inner>);

struct Inner {
    source: Source,
    /// Entities whose structure matched the confirmed one at the start.
    ready: Vec<EntityKind>,
    slots: Arc<Semaphore>,
    failures: Mutex<(u32, Option<Clock>)>,
}

/// Opens the database and compares its structure with the confirmed one.
pub fn open(source: Source) -> anyhow::Result<DatabaseWorld> {
    let mut ready = Vec::new();
    for (&kind, entity) in &source.mapping.entities {
        match source.schema_digest(kind) {
            Ok(digest) if entity.confirmed_schema.as_ref() == Some(&digest) => {
                anyhow::ensure!(
                    !source.database.session()?.may_write(entity)?,
                    "The account may change {}; it must only be able to read",
                    kind.name()
                );
                ready.push(kind);
            }
            Ok(_) | Err(ReadError::SchemaChanged | ReadError::TypeMismatch) => eprintln!(
                "{} is off: its structure is not the confirmed one; run database-check",
                kind.name()
            ),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(DatabaseWorld(Arc::new(Inner {
        source,
        ready,
        slots: Arc::new(Semaphore::new(CONCURRENCY)),
        failures: Mutex::new((0, None)),
    })))
}

/// Prints what people need to confirm a mapping: structure digests, unregistered codes and counts.
/// It names tables and codes, so it is for the deployer and never published.
pub fn check(source: &Source) -> anyhow::Result<bool> {
    if let Some(problem) = source.database.connection_problem() {
        anyhow::bail!("The database cannot be reached: {problem}");
    }
    let mut entities = Map::new();
    let mut passed = true;
    for (&kind, entity) in &source.mapping.entities {
        let digest = source.schema_digest(kind);
        let confirmed = digest.as_ref().ok() == entity.confirmed_schema.as_ref();
        let session = source.database.session()?;
        let may_write = session.may_write(entity);
        let mut report = json!({
            "columns": session.describe(entity).unwrap_or_default(),
            "account_may_write": may_write.ok(),
            "schema": digest.as_ref().ok(), "confirmed": confirmed && digest.is_ok(),
            "problem": digest.err().map(|error| error.to_string()),
        });
        if report["confirmed"] == true {
            let began = Clock::now();
            match check_rows(source, kind) {
                Ok(rows) => {
                    report["rows"] = rows;
                    report["milliseconds"] = json!(began.elapsed().as_millis() as u64);
                }
                Err(error) => report["problem"] = json!(error.to_string()),
            }
        }
        passed &= report["confirmed"] == true
            && report["problem"].is_null()
            && report["account_may_write"] == false;
        entities.insert(kind.name().into(), report);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "ok": passed, "entities": entities,
            "consistent_reads": source.database.session()?.consistent(),
        }))?
    );
    Ok(passed)
}

/// Reads the last seven days of an entity the way queries do.
fn check_rows(source: &Source, kind: EntityKind) -> Result<Value, ReadError> {
    let read = source.read()?;
    let snapshot = read.cutoff()?.unwrap_or_else(Utc::now);
    let window = snapshot - MAX_WINDOW..snapshot;
    let codes = |codes: Vec<Coded>| {
        let mut unmapped = BTreeMap::<String, u64>::new();
        for code in codes {
            if let (None, Some(source)) = (code.value, code.source) {
                *unmapped.entry(source).or_default() += 1;
            }
        }
        unmapped
    };
    Ok(match kind {
        EntityKind::WorkOrder => {
            let (orders, more) = read.work_orders(None, 1000)?;
            json!({"read": orders.len(), "more": more,
                "unmapped_codes": codes(orders.into_iter().map(|order| order.status).collect())})
        }
        EntityKind::Equipment => json!({"read": read.equipment()?.len()}),
        EntityKind::EquipmentState => {
            let rows = read.states(&window)?;
            let count = rows.len();
            let unmapped = codes(rows.iter().map(|row| row.state.clone()).collect());
            json!({"read": count, "unmapped_codes": unmapped,
                "gaps": History::new(rows, &window, snapshot).gaps})
        }
        EntityKind::Output => {
            let rows = read.output(&window)?;
            let totals = facts::output(rows, &window, MAX_WINDOW)?;
            json!({"read": totals.records, "gaps": totals.gaps,
                "good": totals.total.good.to_string(), "scrap": totals.total.scrap.to_string()})
        }
        EntityKind::ProcessRoute => json!({"schema_only": true}),
        EntityKind::Cutoff => json!({"as_of": snapshot.to_rfc3339()}),
    })
}

impl ServerHandler for DatabaseWorld {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mom-mcp", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = json!({
            "type": "object", "additionalProperties": false, "required": ["operation", "arguments"],
            "properties": {"operation": {"type": "string", "maxLength": 120}, "arguments": {"type": "object"}}
        });
        let mut query = Tool::new(
            QUERY,
            "Run a named read-only query from the capability card.",
            schema.as_object().unwrap().clone(),
        );
        query.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
        Ok(ListToolsResult::with_all_items(vec![
            world::describe_tool(),
            world::observe_tool("Read work orders in this world."),
            query,
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let result = match request.name.as_ref() {
            DESCRIBE if args.is_empty() => self.0.describe(),
            DESCRIBE => fail("INVALID_ARGUMENT", "no arguments expected"),
            OBSERVE => match world::observe_selection(&args, world::OBJECT_WORK_ORDER) {
                Ok((id, limit)) => {
                    let id = id.map(str::to_owned);
                    self.run(EntityKind::WorkOrder, move |inner| {
                        inner.observe(id.as_deref(), limit)
                    })
                    .await
                }
                Err(error) => error,
            },
            QUERY => self.query(args).await,
            SUBSCRIBE => fail(
                "UNSUPPORTED_CAPABILITY",
                "this world does not publish events",
            ),
            _ => return Err(ErrorData::invalid_params("Unknown tool", None)),
        };
        Ok(CallToolResult::structured(result).into())
    }
}

/// Why a query was refused or failed.
enum Refusal {
    Read(ReadError),
    Invalid(&'static str),
    RouteUnavailable,
    CursorChanged,
}

impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

type Answer = Result<Value, Refusal>;

impl DatabaseWorld {
    async fn query(&self, mut args: Map<String, Value>) -> Value {
        let (operation, arguments) = (args.remove("operation"), args.remove("arguments"));
        let (Some(Value::String(operation)), Some(Value::Object(arguments)), true) =
            (operation, arguments, args.is_empty())
        else {
            return refuse(&Refusal::Invalid("Invalid operation or arguments"));
        };
        let needs = match operation.as_str() {
            LIST | OVERVIEW => EntityKind::Equipment,
            INTERVALS => EntityKind::EquipmentState,
            route::ID => EntityKind::ProcessRoute,
            OUTPUT => EntityKind::Output,
            _ => return refuse(&Refusal::Invalid("Invalid operation or arguments")),
        };
        self.run(needs, move |inner| {
            let (data, extra) = match operation.as_str() {
                LIST => inner.list(&arguments)?,
                OVERVIEW => inner.overview(&arguments)?,
                INTERVALS => inner.intervals(&arguments)?,
                route::ID => (route::query(&inner.source, &arguments)?, Extra::default()),
                _ => inner.output(&arguments)?,
            };
            Ok(inner.envelope(&operation, data, extra))
        })
        .await
    }

    /// Runs a blocking read within the limits that protect the customer's database.
    async fn run(
        &self,
        needs: EntityKind,
        read: impl FnOnce(&Inner) -> Answer + Send + 'static,
    ) -> Value {
        if !self.0.enabled(needs) {
            return if self.0.source.has(needs) {
                refuse(&Refusal::Read(ReadError::SchemaChanged))
            } else {
                protocol(fail("UNSUPPORTED_CAPABILITY", "this read is not connected"))
            };
        }
        if self.0.paused() {
            return refuse(&Refusal::Read(ReadError::Unavailable));
        }
        let slot = self.0.slots.clone().acquire_owned();
        let Ok(Ok(slot)) = tokio::time::timeout(TIME_LIMIT, slot).await else {
            return refuse(&Refusal::Read(ReadError::TimedOut));
        };
        let inner = self.0.clone();
        let work = tokio::task::spawn_blocking(move || {
            // Held until the read has really ended, also when nobody waits for it any more.
            let _slot = slot;
            read(&inner)
        });
        // A silent network can hold a driver longer than its own limits.
        let answer = match tokio::time::timeout(TIME_LIMIT + GRACE, work).await {
            Ok(answer) => answer.unwrap_or(Err(Refusal::Read(ReadError::InvalidData))),
            Err(_) => Err(Refusal::Read(ReadError::TimedOut)),
        };
        self.0.note(&answer);
        let reply = answer.unwrap_or_else(|refusal| refuse(&refusal));
        match serde_json::to_vec(&reply) {
            Ok(bytes) if bytes.len() <= MAX_RESPONSE_BYTES => reply,
            _ => refuse(&Refusal::Read(ReadError::TooManyRows)),
        }
    }
}

fn protocol(mut reply: Value) -> Value {
    reply["protocol_version"] = json!(world::PROTOCOL_VERSION);
    reply
}

fn refuse(refusal: &Refusal) -> Value {
    protocol(match refusal {
        Refusal::Invalid(message) => fail("INVALID_ARGUMENT", message),
        Refusal::RouteUnavailable => fail(
            "ROUTE_UNAVAILABLE",
            "No complete, currently effective approved route for this revision",
        ),
        Refusal::CursorChanged => fail(
            "INVALID_CURSOR",
            "The source changed between pages; read again from the first page",
        ),
        Refusal::Read(ReadError::InvalidData) => fail(
            "INVALID_SOURCE_RESPONSE",
            "The source returned rows that contradict its mapping",
        ),
        Refusal::Read(ReadError::SchemaChanged | ReadError::TypeMismatch) => fail(
            "INVALID_SOURCE_RESPONSE",
            "The source structure changed and needs a new confirmation",
        ),
        Refusal::Read(ReadError::TooManyRows) => fail(
            "WORLD_UNAVAILABLE",
            "The result exceeds its size limit; choose a shorter window",
        ),
        Refusal::Read(ReadError::TimedOut) => {
            fail("WORLD_UNAVAILABLE", "The source did not answer in time")
        }
        Refusal::Read(ReadError::Unavailable) => {
            fail("WORLD_UNAVAILABLE", "The source is not available")
        }
    })
}

/// The window of a query and the moment its answer describes.
struct Scope {
    snapshot: Instant,
    /// The customer's own statement of completeness, when it has one.
    cutoff: Option<Instant>,
    window: Range<Instant>,
}

#[derive(Default)]
struct Extra {
    cutoff: Option<Instant>,
    /// Same on every page of one read, and different once the source changed.
    token: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    snapshot: i64,
    from: i64,
    to: i64,
    offset: usize,
    digest: String,
}

/// Query arguments. Whatever is left over at the end was not declared.
struct Arguments(Map<String, Value>);

impl Arguments {
    fn text(&mut self, name: &str) -> Result<Option<String>, Refusal> {
        match self.0.remove(name) {
            None => Ok(None),
            Some(Value::String(text)) if (1..=256).contains(&text.chars().count()) => {
                Ok(Some(text))
            }
            Some(_) => Err(Refusal::Invalid("Invalid operation or arguments")),
        }
    }

    fn instant(&mut self, name: &str) -> Result<Option<Instant>, Refusal> {
        self.text(name)?
            .map(|text| DateTime::parse_from_rfc3339(&text).map(|at| at.to_utc()))
            .transpose()
            .map_err(|_| Refusal::Invalid("Times need a date, a clock time and a UTC offset"))
    }

    fn number(&mut self, name: &str, default: u64, range: Range<u64>) -> Result<u64, Refusal> {
        match self.0.remove(name) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .filter(|number| range.contains(number))
                .ok_or(Refusal::Invalid("Invalid operation or arguments")),
        }
    }

    fn cursor(&mut self) -> Result<Option<Cursor>, Refusal> {
        self.text("cursor")?
            .map(|text| serde_json::from_str(&text))
            .transpose()
            .map_err(|_| Refusal::Invalid("Invalid cursor"))
    }

    fn done(self) -> Result<(), Refusal> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Invalid("Invalid operation or arguments"))
        }
    }
}

struct Page {
    limit: usize,
    cursor: Option<Cursor>,
}

impl Page {
    fn take(arguments: &mut Arguments, default: u64) -> Result<Self, Refusal> {
        Ok(Self {
            limit: arguments.number("limit", default, 1..world::MANAGER_LIMIT_MAX + 1)? as usize,
            cursor: arguments.cursor()?,
        })
    }

    /// Cuts one page and refuses to continue a list that is no longer the same.
    fn cut(
        &self,
        items: Vec<Value>,
        scope: &Scope,
    ) -> Result<(Vec<Value>, Value, String), Refusal> {
        let digest = digest(&items);
        let offset = match &self.cursor {
            None => 0,
            Some(cursor) if cursor.digest == digest && cursor.offset < items.len() => cursor.offset,
            Some(_) => return Err(Refusal::CursorChanged),
        };
        let end = items.len().min(offset + self.limit);
        let next = (end < items.len()).then(|| Cursor {
            snapshot: scope.snapshot.timestamp_millis(),
            from: scope.window.start.timestamp_millis(),
            to: scope.window.end.timestamp_millis(),
            offset: end,
            digest: digest.clone(),
        });
        let next = next.map(|cursor| serde_json::to_string(&cursor).expect("cursor"));
        let page = items.into_iter().skip(offset).take(end - offset).collect();
        Ok((page, json!(next), digest))
    }
}

fn digest(value: &impl Serialize) -> String {
    Sha256::digest(serde_json::to_vec(value).expect("JSON"))
        .iter()
        .take(12)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Inner {
    fn enabled(&self, kind: EntityKind) -> bool {
        self.ready.contains(&kind)
            // A changed cutoff would silently move the meaning of every answer.
            && self.usable(EntityKind::Cutoff)
            && (kind != EntityKind::Equipment
                || (self.usable(EntityKind::EquipmentState) && self.usable(EntityKind::Output)))
            && (kind != EntityKind::EquipmentState || self.ready.contains(&EntityKind::Equipment))
    }

    /// Mapped entities must be confirmed. Ones that are not mapped are left out of the answer.
    fn usable(&self, kind: EntityKind) -> bool {
        !self.source.has(kind) || self.ready.contains(&kind)
    }

    fn paused(&self) -> bool {
        let failures = self.failures.lock().expect("failure count");
        failures.1.is_some_and(|until| Clock::now() < until)
    }

    fn note(&self, answer: &Answer) {
        let mut failures = self.failures.lock().expect("failure count");
        match answer {
            Err(Refusal::Read(ReadError::Unavailable | ReadError::TimedOut)) => {
                failures.0 += 1;
                if failures.0 >= FAILURES {
                    *failures = (0, Some(Clock::now() + PAUSE));
                }
            }
            _ => *failures = (0, None),
        }
    }

    fn show(&self, at: Instant) -> Value {
        json!(
            at.with_timezone(&self.source.mapping.timezone)
                .to_rfc3339_opts(SecondsFormat::AutoSi, false)
        )
    }

    fn scope(
        &self,
        read: &mom_database_connector::records::Read<'_>,
        arguments: &mut Arguments,
        cursor: Option<&Cursor>,
    ) -> Result<Scope, Refusal> {
        let (from, to) = (arguments.instant("from")?, arguments.instant("to")?);
        let now = Utc::now().trunc_subsecs(0);
        let cutoff = read.cutoff()?.map(|at| at.min(now));
        if let Some(cursor) = cursor {
            let at = |millis| {
                DateTime::from_timestamp_millis(millis).ok_or(Refusal::Invalid("Invalid cursor"))
            };
            let scope = Scope {
                snapshot: at(cursor.snapshot)?,
                cutoff,
                window: at(cursor.from)?..at(cursor.to)?,
            };
            // The first page fixed the window. Repeating the same bounds is harmless.
            let same = from.is_none_or(|from| from == scope.window.start)
                && to.is_none_or(|to| to == scope.window.end);
            let sound = scope.window.start < scope.window.end
                && scope.window.end - scope.window.start <= MAX_WINDOW
                && scope.window.end <= scope.snapshot
                && scope.snapshot <= now;
            return if same && sound {
                Ok(scope)
            } else {
                Err(Refusal::Invalid("Invalid cursor"))
            };
        }
        let snapshot = cutoff.unwrap_or(now);
        let to = to.unwrap_or(snapshot);
        let from = from.unwrap_or(to - DEFAULT_WINDOW);
        if from >= to || to - from > MAX_WINDOW || to > snapshot {
            return Err(Refusal::Invalid(
                "The window must be at most seven days and end by the snapshot",
            ));
        }
        Ok(Scope {
            snapshot,
            cutoff,
            window: from..to,
        })
    }

    fn envelope(&self, operation: &str, data: Value, extra: Extra) -> Value {
        json!({
            "ok": true, "protocol_version": world::PROTOCOL_VERSION, "operation": operation,
            "as_of": world::now_rfc3339(), "time_base": "rfc3339",
            "time_context": self.time_context(&extra), "data": data, "truncated": false,
        })
    }

    fn time_context(&self, extra: &Extra) -> Value {
        let mut context = source_time_context(
            "live_source",
            &json!(world::now_rfc3339()),
            &Value::Null,
            "captured",
        );
        if let Some(cutoff) = extra.cutoff {
            context["business_as_of"] = self.show(cutoff);
        }
        if let Some(token) = &extra.token {
            context["coverage"]["consistency_token"] = json!(token);
        }
        context
    }

    fn observe(&self, id: Option<&str>, limit: usize) -> Answer {
        let read = self.source.read()?;
        let cutoff = read.cutoff()?;
        let (orders, more) = read.work_orders(id, limit)?;
        let observed_at = world::now_rfc3339();
        let unit = self.source.unit(EntityKind::WorkOrder);
        let objects: Vec<_> = orders
            .into_iter()
            .map(|order| {
                json!({
                    "ref": {"type": world::OBJECT_WORK_ORDER, "id": order.number},
                    "state": {
                        "work_order": order.number,
                        "status": order.status.value,
                        // The source's own code, so an unregistered one is visible as such.
                        "source_status": order.status.source,
                        "status_issue": order.status.issue(),
                        "product_name": order.product_name,
                        "planned_quantity": order.planned_quantity.map(|quantity| quantity.json()),
                        "unit": unit,
                        "due_at": order.due_at.known().map(|at| self.show(at)),
                        "due_issue": order.due_at.issue(),
                    },
                    "observed_at": observed_at,
                })
            })
            .collect();
        Ok(json!({
            "ok": true, "protocol_version": world::PROTOCOL_VERSION, "objects": objects,
            "as_of": observed_at, "time_base": "rfc3339", "cursor": null, "truncated": more,
            "consistency": "per_source",
            "time_context": self.time_context(&Extra { cutoff, token: None }),
        }))
    }

    fn list(&self, arguments: &Map<String, Value>) -> Result<(Value, Extra), Refusal> {
        Arguments(arguments.clone()).done()?;
        let read = self.source.read()?;
        let cutoff = read.cutoff()?;
        let equipment: Vec<_> = read
            .equipment()?
            .into_iter()
            .map(|row| {
                json!({"equipment_id":row.id,"equipment_name":row.name,"equipment_type":row.kind,
                    "line_id":row.line,"work_center_id":row.center})
            })
            .collect();
        Ok((
            json!({ "equipment": equipment }),
            Extra {
                cutoff,
                token: None,
            },
        ))
    }

    fn overview(&self, arguments: &Map<String, Value>) -> Result<(Value, Extra), Refusal> {
        let mut arguments = Arguments(arguments.clone());
        let page = Page::take(&mut arguments, 25)?;
        let filters = [
            arguments.text("equipment_id")?,
            arguments.text("line_id")?,
            arguments.text("work_center_id")?,
        ];
        let read = self.source.read()?;
        let scope = self.scope(&read, &mut arguments, page.cursor.as_ref())?;
        arguments.done()?;
        let equipment = read.equipment()?;
        let mut gaps = Gaps::new();
        let history = if self.source.has(EntityKind::EquipmentState) {
            // Up to the snapshot, because the current state does not depend on the window.
            let window = scope.window.start..scope.snapshot + TimeDelta::seconds(1);
            let mut history = History::new(read.states(&window)?, &window, scope.snapshot);
            history.count_unknown(|id| equipment.iter().any(|row| row.id == id));
            gaps.append(&mut history.gaps);
            Some(history)
        } else {
            None
        };
        let output = if self.source.has_field(EntityKind::Output, "equipment_id") {
            let totals = facts::output(read.output(&scope.window)?, &scope.window, MAX_WINDOW)?;
            if totals.without_equipment > 0 {
                gaps.insert("OUTPUT_WITHOUT_EQUIPMENT", totals.without_equipment);
            }
            for (reason, count) in &totals.gaps {
                *gaps.entry(reason).or_default() += count;
            }
            // A record that fits no machine could belong to any of them.
            (totals.without_equipment == 0 && totals.gaps.is_empty()).then_some(totals.by_equipment)
        } else {
            None
        };
        let mut groups = BTreeMap::<(u8, Option<String>, Option<String>), Group>::new();
        let mut items = Vec::new();
        for row in &equipment {
            let mismatch = |filter: &Option<String>, value: Option<&str>| {
                filter
                    .as_deref()
                    .is_some_and(|wanted| Some(wanted) != value)
            };
            if mismatch(&filters[0], Some(&row.id))
                || mismatch(&filters[1], row.line.as_deref())
                || mismatch(&filters[2], row.center.as_deref())
            {
                continue;
            }
            let device = self.device(row, history.as_ref(), output.as_ref(), &scope);
            let keys = [
                Some((0, None, None)),
                row.line.as_ref().map(|line| (1, Some(line.clone()), None)),
                row.center
                    .as_ref()
                    .map(|center| (2, row.line.clone(), Some(center.clone()))),
            ];
            for key in keys.into_iter().flatten() {
                groups.entry(key).or_default().add(&device);
            }
            items.push(device.json);
        }
        let (items, next, token) = page.cut(items, &scope)?;
        let groups: Vec<_> = groups
            .into_iter()
            .map(|((_, line, center), group)| group.json(line, center))
            .collect();
        let data = json!({
            "snapshot_time": self.show(scope.snapshot), "from": self.show(scope.window.start),
            "to": self.show(scope.window.end), "site_id": self.source.mapping.site,
            "event_cursor": null, "groups": groups, "items": items, "next_cursor": next,
            "data_gaps": gap_list(&gaps), "output_unit": self.source.unit(EntityKind::Output),
        });
        Ok((
            data,
            Extra {
                cutoff: scope.cutoff,
                token: Some(token),
            },
        ))
    }

    fn device(
        &self,
        row: &Equipment,
        history: Option<&History>,
        output: Option<&BTreeMap<String, Quantities>>,
        scope: &Scope,
    ) -> Device {
        let segments =
            history.map(|history| history.segments(&row.id, &scope.window, scope.snapshot));
        let states = segments.as_ref().map(|segments| {
            let mut minutes: BTreeMap<&str, f64> =
                EQUIPMENT_STATES.iter().map(|&state| (state, 0.0)).collect();
            let mut unobserved = 0.0;
            for segment in segments {
                let span = segment.minutes(&scope.window, scope.snapshot);
                match &segment.status {
                    Status::Known(state) => {
                        *minutes.get_mut(state.as_str()).expect("state") += span
                    }
                    Status::Gap(..) => unobserved += span,
                }
            }
            (minutes, unobserved)
        });
        let faults: Option<Vec<&Segment>> = segments.as_ref().map(|segments| {
            segments
                .iter()
                .filter(|segment| segment.status == Status::Known("fault".into()))
                .collect()
        });
        let open = |segment: &&&Segment| segment.end.is_none_or(|end| end > scope.window.end);
        let fault_minutes = states.as_ref().map(|(minutes, _)| minutes["fault"]);
        let unrecovered = faults
            .as_ref()
            .map(|faults| faults.iter().filter(open).count());
        let completed = output.map(|output| output.get(&row.id).copied().unwrap_or_default());
        let fault = |segment: &&Segment| {
            json!({"start_at": self.show(segment.start),
                "end_at": segment.end.filter(|&end| end <= scope.window.end).map(|end| self.show(end)),
                "event_cursor": null, "component_id": null, "fault_type": null, "reason": null})
        };
        // Nothing here is evidence for plans, cycle times or inspections, so those stay empty.
        let json = json!({
            "equipment_id": row.id, "equipment_name": row.name, "equipment_type": row.kind,
            "line_id": row.line, "work_center_id": row.center,
            "current_state": history.and_then(|history| history.current(&row.id, scope.snapshot)),
            "efficiency": no_efficiency(),
            "reliability": {
                "fault_history_available": faults.is_some(),
                "fault_minutes": fault_minutes.map(minutes),
                "fault_starts": faults.as_ref().map(|faults| faults.iter()
                    .filter(|segment| segment.start >= scope.window.start).count()),
                "recovered_count": null,
                "unrecovered": faults.as_ref().map(|faults| faults.iter().filter(open).copied()
                    .map(|segment| fault(&segment)).collect::<Vec<_>>()),
                "faults": faults.as_ref().map(|faults| faults.iter().map(fault).collect::<Vec<_>>()),
                "mttr_minutes": null, "mtbf_minutes": null, "operating_minutes": null,
                "planned_fault_overlap_minutes": null,
            },
            "states": states.as_ref().map(|(by_state, unobserved)| {
                let observed: f64 = by_state.values().sum();
                json!({
                    "minutes": by_state.iter().map(|(state, &span)| (*state, minutes(span)))
                        .collect::<BTreeMap<_, _>>(),
                    "share_of_observed_minutes": by_state.iter()
                        .map(|(state, span)| (*state, (observed > 0.0).then(|| span / observed)))
                        .collect::<BTreeMap<_, _>>(),
                    "unobserved_minutes": minutes(*unobserved),
                })
            }),
            "output": {
                "completed_quantity": completed.map(|sum| (sum.good + sum.scrap).json()),
                "quantity_during_peer_fault": null,
            },
            "maintenance": {"repair_starts_by_type": null, "in_progress": null, "preventive_backlog": null},
        });
        Device {
            json,
            fault_minutes,
            unrecovered,
            completed,
        }
    }

    fn intervals(&self, arguments: &Map<String, Value>) -> Result<(Value, Extra), Refusal> {
        let mut arguments = Arguments(arguments.clone());
        let page = Page::take(&mut arguments, world::MANAGER_LIMIT_MAX)?;
        let filter = arguments.text("equipment_id")?;
        let read = self.source.read()?;
        let scope = self.scope(&read, &mut arguments, page.cursor.as_ref())?;
        arguments.done()?;
        let equipment = read.equipment()?;
        if let Some(filter) = &filter
            && !equipment.iter().any(|row| &row.id == filter)
        {
            return Err(Refusal::Invalid("Unknown equipment"));
        }
        let mut history = History::new(read.states(&scope.window)?, &scope.window, scope.snapshot);
        history.count_unknown(|id| equipment.iter().any(|row| row.id == id));
        let mut items = Vec::new();
        for row in &equipment {
            if filter.as_ref().is_some_and(|filter| filter != &row.id) {
                continue;
            }
            for segment in history.segments(&row.id, &scope.window, scope.snapshot) {
                items.push(self.interval(&row.id, &segment));
            }
        }
        let (items, next, token) = page.cut(items, &scope)?;
        let data = json!({
            "snapshot_time": self.show(scope.snapshot), "from": self.show(scope.window.start),
            "to": self.show(scope.window.end), "event_cursor": null, "items": items,
            "next_cursor": next, "data_gaps": gap_list(&history.gaps),
        });
        Ok((
            data,
            Extra {
                cutoff: scope.cutoff,
                token: Some(token),
            },
        ))
    }

    fn interval(&self, equipment: &str, segment: &Segment) -> Value {
        let end = segment.end.map(|end| self.show(end));
        match &segment.status {
            Status::Known(state) => json!({
                "equipment_id": equipment, "state": state, "start_at": self.show(segment.start),
                "end_at": end, "ongoing": segment.end.is_none(), "reason": null,
                // The mapping has no cause columns, so a state that calls for one lacks it.
                "reason_missing": matches!(state.as_str(), "fault" | "starved" | "changeover" | "idle"),
            }),
            Status::Gap(reason, source) => json!({
                "equipment_id": equipment, "start_at": self.show(segment.start), "end_at": end,
                "gap_reason": reason, "source_state": source,
            }),
        }
    }

    fn output(&self, arguments: &Map<String, Value>) -> Result<(Value, Extra), Refusal> {
        let mut arguments = Arguments(arguments.clone());
        let bucket = arguments.number("bucket_minutes", 60, 1..1441)?;
        let read = self.source.read()?;
        let scope = self.scope(&read, &mut arguments, None)?;
        arguments.done()?;
        let bucket = TimeDelta::minutes(bucket as i64);
        let span = scope.window.end - scope.window.start;
        if span.num_milliseconds() > bucket.num_milliseconds() * MAX_BUCKETS {
            return Err(Refusal::Invalid("Choose longer buckets for this window"));
        }
        let totals = facts::output(read.output(&scope.window)?, &scope.window, bucket)?;
        // Without a scrap column nothing is known about scrap. That is not zero scrap.
        let scrap_known = self.source.has_field(EntityKind::Output, "scrap_quantity")
            || self.source.has_field(EntityKind::Output, "disposition");
        let quantities = |sum: &Quantities| {
            json!({"good_quantity": sum.good.json(),
                "scrap_quantity": scrap_known.then(|| sum.scrap.json())})
        };
        let row = |mut value: Value, extra: Value| {
            let target = value.as_object_mut().expect("quantities");
            target.extend(extra.as_object().expect("fields").clone());
            value
        };
        let buckets: Vec<_> = totals
            .buckets
            .iter()
            .zip(0..)
            .map(|(sum, index)| {
                let start = scope.window.start + bucket * index;
                row(
                    quantities(sum),
                    json!({"start_at": self.show(start),
                        "end_at": self.show((start + bucket).min(scope.window.end))}),
                )
            })
            .collect();
        let by_equipment = self
            .source
            .has_field(EntityKind::Output, "equipment_id")
            .then(|| {
                totals
                    .by_equipment
                    .iter()
                    .map(|(id, sum)| row(quantities(sum), json!({ "equipment_id": id })))
                    .collect::<Vec<_>>()
            });
        let data = row(
            quantities(&totals.total),
            json!({
                "snapshot_time": self.show(scope.snapshot), "from": self.show(scope.window.start),
                "to": self.show(scope.window.end), "site_id": self.source.mapping.site,
                "unit": self.source.unit(EntityKind::Output), "record_count": totals.records,
                "reversed_count": totals.reversed, "without_equipment_count": totals.without_equipment,
                "buckets": buckets, "by_equipment": by_equipment,
                "complete": totals.gaps.is_empty(), "data_gaps": gap_list(&totals.gaps),
            }),
        );
        Ok((
            data,
            Extra {
                cutoff: scope.cutoff,
                token: None,
            },
        ))
    }

    fn describe(&self) -> Value {
        let mapping = &self.source.mapping;
        let mut card = json!({
            "access_mode": "read_only", "object_types": [world::OBJECT_WORK_ORDER], "event_kinds": [],
            "snapshot_consistency": "per_source", "time_context_version": 1, "actions": [],
            "card_version": "1.2", "domain": {"id": "mes", "label": "制造执行"},
            "source": {"system": "database", "label": mapping.source_label, "version": "unknown",
                "mapping_version": mapping.version},
            "identifiers": [], "operations": self.operations(),
        });
        revise_card(&mut card);
        json!({"ok": true, "protocol_version": world::PROTOCOL_VERSION, "capabilities": card})
    }

    fn operations(&self) -> Vec<Value> {
        let scope = json!({"limits": [
            {"dimension": "site", "value": self.source.mapping.site, "enforcement": "binding"}
        ]});
        let status = |operation: &mut Value, kind: EntityKind| {
            operation["scope"] = scope.clone();
            if self.enabled(kind) {
                operation["status"] = json!("enabled");
                operation["maturity"] = json!("prototype");
            } else if self.source.has(kind) {
                operation["status"] = json!("source_unavailable");
                operation["reason"] = json!("来源的表结构与已确认的不一致，需要重新确认映射");
            } else {
                operation["status"] = json!("not_connected");
                operation["reason"] = json!("没有映射对应的数据");
            }
        };
        let mut operations = Vec::new();
        for (id, label, mode) in [
            ("mes.work_order.observe_get", "观察指定工单", "get"),
            ("mes.work_order.observe_list", "观察工单列表", "list"),
        ] {
            let mut operation = json!({"id": id, "label": label, "kind": "observe",
                "capability": "work_order", "object_type": world::OBJECT_WORK_ORDER, "mode": mode});
            status(&mut operation, EntityKind::WorkOrder);
            operations.push(operation);
        }
        for (id, label, capability, produces, kind, parameters, fields) in [
            (
                LIST,
                "列出设备",
                "equipment",
                "equipment_list@2",
                EntityKind::Equipment,
                vec![],
                list_fields(),
            ),
            (
                OVERVIEW,
                "读取设备总览",
                "equipment",
                "equipment_overview@2",
                EntityKind::Equipment,
                window_parameters(&[
                    "cursor",
                    "limit",
                    "equipment_id",
                    "line_id",
                    "work_center_id",
                ]),
                overview_fields(),
            ),
            (
                INTERVALS,
                "读取设备状态区间",
                "equipment",
                "equipment_state_intervals@2",
                EntityKind::EquipmentState,
                window_parameters(&["cursor", "limit", "equipment_id"]),
                interval_fields(),
            ),
            (
                OUTPUT,
                "读取窗口产量",
                "production",
                "production_output@1",
                EntityKind::Output,
                window_parameters(&["bucket_minutes"]),
                output_fields(),
            ),
        ] {
            let mut operation = json!({"id": id, "label": label, "kind": "query",
                "capability": capability, "produces": produces, "freshness": {"mode": "live"},
                "parameters": parameters, "fields": fields});
            status(&mut operation, kind);
            operations.push(operation);
        }
        if self.source.has(EntityKind::ProcessRoute) {
            let mut operation = route::card();
            status(&mut operation, EntityKind::ProcessRoute);
            operations.push(operation);
        }
        operations
    }
}

struct Device {
    json: Value,
    fault_minutes: Option<f64>,
    unrecovered: Option<usize>,
    completed: Option<Quantities>,
}

#[derive(Default)]
struct Group {
    count: u64,
    fault_minutes: f64,
    unrecovered: usize,
    completed: Quantities,
    /// Whether the source has state history and output by equipment at all.
    states: bool,
    output: bool,
}

impl Group {
    fn add(&mut self, device: &Device) {
        self.count += 1;
        self.fault_minutes += device.fault_minutes.unwrap_or_default();
        self.unrecovered += device.unrecovered.unwrap_or_default();
        self.states |= device.fault_minutes.is_some();
        if let Some(completed) = device.completed {
            self.output = true;
            self.completed.good = self.completed.good + completed.good;
            self.completed.scrap = self.completed.scrap + completed.scrap;
        }
    }

    fn json(self, line: Option<String>, center: Option<String>) -> Value {
        json!({
            "line_id": line, "work_center_id": center, "equipment_count": self.count,
            "completed_quantity": self.output.then(|| (self.completed.good + self.completed.scrap).json()),
            "fault_minutes": self.states.then(|| minutes(self.fault_minutes)),
            "unrecovered_fault_count": self.states.then_some(self.unrecovered),
            "quantity_during_peer_fault": null, "preventive_backlog_count": null,
            "efficiency": no_efficiency(),
        })
    }
}

/// Whole minutes stay integers; real clocks also give fractions, kept to two decimals.
fn minutes(value: f64) -> Value {
    let rounded = (value * 100.0).round() / 100.0;
    if rounded.fract() == 0.0 {
        json!(rounded as i64)
    } else {
        json!(rounded)
    }
}

fn gap_list(gaps: &Gaps) -> Vec<Value> {
    gaps.iter()
        .map(|(reason, count)| json!({"reason": reason, "count": count}))
        .collect()
}

const EFFICIENCY: [(&str, &str); 9] = [
    ("availability", "可用率"),
    ("performance", "性能率"),
    ("quality", "质量率"),
    ("oee", "综合设备效率"),
    ("planned_minutes", "计划生产时间"),
    ("operating_minutes", "运行时间"),
    ("ideal_production_seconds", "理想产出所需时间"),
    ("inspected_quantity", "已检数量"),
    ("first_pass_quantity", "首检通过数量"),
];

fn no_efficiency() -> Value {
    EFFICIENCY
        .iter()
        .map(|&(name, _)| (name.to_owned(), Value::Null))
        .collect::<Map<_, _>>()
        .into()
}

fn window_parameters(extra: &[&str]) -> Vec<Value> {
    let instant = |name| {
        json!({"name": name, "type": "string", "required": false, "max_length": 64,
            "description": "带时区偏移的 RFC 3339 时刻"})
    };
    let mut parameters = vec![instant("from"), instant("to")];
    for &name in extra {
        parameters.push(match name {
            "limit" => world::integer_card_param(name, false, 1, world::MANAGER_LIMIT_MAX),
            "bucket_minutes" => world::integer_card_param(name, false, 1, 1440),
            _ => json!({"name": name, "type": "string", "required": false, "max_length": 256}),
        });
    }
    parameters
}

fn field(name: &str, kind: &str, meaning: &str) -> Value {
    json!({"name": name, "type": kind, "meaning": meaning, "nullable": false})
}

fn optional(name: &str, kind: &str, meaning: &str, null_means: &str) -> Value {
    json!({"name": name, "type": kind, "meaning": meaning, "nullable": true, "null_means": null_means})
}

fn with_unit(mut field: Value, unit: &str) -> Value {
    field["unit"] = json!(unit);
    field
}

fn moment(name: &str, meaning: &str) -> Value {
    with_unit(field(name, "string", meaning), "RFC3339")
}

const UNMAPPED: &str = "客户数据没有映射这一项";

fn window_fields() -> Vec<Value> {
    vec![
        moment(
            "snapshot_time",
            "数据所在截面的时刻：客户库声明的完整截止时刻，没有时为采集时刻",
        ),
        moment("from", "查询窗口起点"),
        moment("to", "查询窗口终点，不含当刻"),
        field("data_gaps", "array", "未能计入结果的记录，按原因计数"),
        field("data_gaps.reason", "string", "原因代码"),
        field("data_gaps.count", "integer", "记录数"),
    ]
}

fn list_fields() -> Vec<Value> {
    vec![
        field("equipment", "array", "按设备编号排序的设备清单"),
        field("equipment.equipment_id", "string", "设备编号"),
        optional("equipment.equipment_name", "string", "设备名称", UNMAPPED),
        optional("equipment.equipment_type", "string", "机型", UNMAPPED),
        optional("equipment.line_id", "string", "产线编号", UNMAPPED),
        optional("equipment.work_center_id", "string", "工位编号", UNMAPPED),
    ]
}

fn overview_fields() -> Vec<Value> {
    let mut fields = window_fields();
    fields.extend([
        field("site_id", "string", "站点"),
        optional("event_cursor", "integer", "事件水位", "数据库来源没有事件"),
        optional("output_unit", "string", "产量单位", UNMAPPED),
        field("groups", "array", "站点、产线或工位汇总"),
        field("groups.equipment_count", "integer", "设备数"),
        optional(
            "groups.line_id",
            "string",
            "产线编号",
            "汇总层级不适用或未配置",
        ),
        optional(
            "groups.work_center_id",
            "string",
            "工位编号",
            "汇总层级不适用或未配置",
        ),
        optional(
            "groups.completed_quantity",
            "number",
            "报工数量，合格加报废，已扣冲销",
            UNMAPPED,
        ),
        with_unit(
            optional(
                "groups.fault_minutes",
                "number",
                "处于故障状态的时间，不含维修",
                UNMAPPED,
            ),
            "min",
        ),
        optional(
            "groups.unrecovered_fault_count",
            "integer",
            "窗口终点仍处于故障状态的设备次数",
            UNMAPPED,
        ),
        field("items", "array", "设备明细"),
        optional("next_cursor", "string", "设备明细续页游标", "已到末页"),
        field("items.equipment_id", "string", "设备编号"),
        optional("items.equipment_name", "string", "设备名称", UNMAPPED),
        optional("items.equipment_type", "string", "设备机型", UNMAPPED),
        optional("items.line_id", "string", "产线编号", UNMAPPED),
        optional("items.work_center_id", "string", "工位编号", UNMAPPED),
        optional(
            "items.current_state",
            "string",
            "截面时刻的设备状态，与查询窗口无关",
            "没有仍在持续的状态记录，或状态代码未登记",
        ),
        field("items.reliability", "object", "故障统计"),
        field(
            "items.reliability.fault_history_available",
            "boolean",
            "是否有状态历史",
        ),
        with_unit(
            optional(
                "items.reliability.fault_minutes",
                "number",
                "处于故障状态的时间，不含维修",
                UNMAPPED,
            ),
            "min",
        ),
        optional(
            "items.reliability.fault_starts",
            "integer",
            "窗口内进入故障状态的次数",
            UNMAPPED,
        ),
        optional(
            "items.reliability.faults",
            "array",
            "窗口内的故障状态",
            UNMAPPED,
        ),
        moment("items.reliability.faults.start_at", "故障开始"),
        with_unit(
            optional(
                "items.reliability.faults.end_at",
                "string",
                "故障状态结束",
                "截止时仍在持续",
            ),
            "RFC3339",
        ),
        optional(
            "items.reliability.unrecovered",
            "array",
            "窗口终点仍在持续的故障状态",
            UNMAPPED,
        ),
        optional("items.states", "object", "设备状态占用", UNMAPPED),
        optional("items.states.minutes", "object", "各状态分钟", UNMAPPED),
        optional(
            "items.states.share_of_observed_minutes",
            "object",
            "各状态占已观测时间的比例",
            UNMAPPED,
        ),
        with_unit(
            optional(
                "items.states.unobserved_minutes",
                "number",
                "没有状态证据的时间",
                UNMAPPED,
            ),
            "min",
        ),
        field("items.output", "object", "产量统计"),
        optional(
            "items.output.completed_quantity",
            "number",
            "报工数量，合格加报废，已扣冲销",
            "没有映射，或有报工记录无法归到设备",
        ),
        field("items.efficiency", "object", "效率与计算依据"),
    ]);
    for (name, meaning) in EFFICIENCY {
        fields.push(optional(
            &format!("items.efficiency.{name}"),
            "number",
            meaning,
            "首期数据库映射不提供计算依据",
        ));
    }
    for state in EQUIPMENT_STATES {
        let path = format!("items.states.minutes.{state}");
        fields.push(with_unit(
            optional(&path, "number", "该状态的时间", UNMAPPED),
            "min",
        ));
    }
    fields
}

fn interval_fields() -> Vec<Value> {
    let gap = "有状态证据";
    let mut fields = window_fields();
    fields.extend([
        optional("event_cursor", "integer", "事件水位", "数据库来源没有事件"),
        field("items", "array", "设备状态及覆盖缺口区间"),
        optional("next_cursor", "string", "区间续页游标", "已到末页"),
        field("items.equipment_id", "string", "设备编号"),
        moment("items.start_at", "区间开始"),
        with_unit(optional("items.end_at", "string", "区间结束", "状态仍在持续"), "RFC3339"),
        optional("items.state", "string", "设备状态", "缺少证据，见 gap_reason"),
        optional("items.ongoing", "boolean", "状态是否仍在持续", "缺少证据"),
        optional("items.gap_reason", "string", &format!(
            "没有状态的原因：没有记录、代码未登记（{UNMAPPED_STATE}）或记录互相矛盾（{STATE_CONFLICT}）"), gap),
        optional("items.source_state", "string", "未登记状态的来源原值", gap),
        optional("items.reason", "object", "故障、待料或换型的业务原因", "首期数据库映射不含原因"),
        optional("items.reason_missing", "boolean", "是否缺少状态原因证据", "缺少证据"),
    ]);
    fields
}

fn output_fields() -> Vec<Value> {
    let mut fields = window_fields();
    fields.extend([
        field("site_id", "string", "站点"),
        field("unit", "string", "数量单位"),
        field("good_quantity", "number", "窗口内合格数量，已扣冲销"),
        optional(
            "scrap_quantity",
            "number",
            "窗口内报废数量，已扣冲销",
            UNMAPPED,
        ),
        field("record_count", "integer", "计入的报工记录数，不含冲销记录"),
        field("reversed_count", "integer", "其中被全部或部分冲销的记录数"),
        field(
            "without_equipment_count",
            "integer",
            "其中没有写明设备的记录数",
        ),
        field("complete", "boolean", "是否没有因数据问题漏计的记录"),
        field("buckets", "array", "按时间段的数量"),
        moment("buckets.start_at", "时间段起点"),
        moment("buckets.end_at", "时间段终点，不含当刻"),
        field("buckets.good_quantity", "number", "合格数量"),
        optional("buckets.scrap_quantity", "number", "报废数量", UNMAPPED),
        optional("by_equipment", "array", "按设备的数量", UNMAPPED),
        field("by_equipment.equipment_id", "string", "设备编号"),
        field("by_equipment.good_quantity", "number", "合格数量"),
        optional(
            "by_equipment.scrap_quantity",
            "number",
            "报废数量",
            UNMAPPED,
        ),
    ]);
    fields
}
