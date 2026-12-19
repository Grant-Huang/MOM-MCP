//! Run-bound, read-only access to committed manufacturing archive samples.

use std::{path::PathBuf, time::Duration};

use chrono::{DateTime, Utc};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{world, world_analysis};

pub(crate) const QUERY: &str = "mes.production.read_archive_trend";
pub(crate) const QUERY_LABEL: &str = "读取归档累计合格产出";
pub(crate) const OBSERVE_ARCHIVE: &str = "mes.production.observe_archive";
pub(crate) const OBSERVE_ARCHIVE_LABEL: &str = "观察生产归档";
const TOOL: &str = "read_production_archive";
const OBJECT: &str = "production_archive";
const MAX_MINUTE: u64 = 90 * 24 * 60 + 1;
const CURSOR_LENGTH: usize = 256;

#[derive(Clone)]
pub(crate) struct ArchiveWorld {
    db: PathBuf,
    site: String,
    run: String,
}

struct Watermark {
    committed: u64,
    /// First minute in the fine section. The seam's recorded point is hourly.
    fine_from: u64,
    settings: crate::production_settings::RunSettings,
}

impl Watermark {
    fn as_of(&self, committed: u64) -> anyhow::Result<String> {
        let seconds = self
            .settings
            .start_seconds()
            .checked_add(i64::try_from(committed)? * 60)
            .ok_or_else(|| anyhow::anyhow!("archive time out of range"))?;
        Ok(DateTime::<Utc>::from_timestamp(seconds, 0)
            .ok_or_else(|| anyhow::anyhow!("archive time out of range"))?
            .to_rfc3339())
    }
}

fn archive_context(run: &str, mark: &Watermark, minute: u64, coverage: Value) -> Value {
    let version: String = Sha256::digest(run.as_bytes())
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    json!({"version":1,"kind":"run_archive","legacy_as_of":"business_cutoff",
        "timeline_version":version,"committed_minute":minute,
        "business_as_of":mark.settings.local_time(minute).ok().map(|time| time.to_rfc3339()),
        "anchor":mark.settings.time_anchor(),"captured_at":mom_mcp::mes_world::captured_at(),
        "watermark":{"kind":"archive_commit","minute":minute},"coverage":coverage})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    from_minute: u64,
    to_minute: u64,
    limit: Option<u64>,
    cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Cursor(String, u64, u64, u64, u64);

impl ArchiveWorld {
    pub(crate) fn bind(db: PathBuf, site: String, run: String) -> anyhow::Result<Self> {
        let service = Self { db, site, run };
        anyhow::ensure!(
            crate::scenario::identifier(&service.run)
                && matches!(service.watermark(&service.connect()?), Ok(Some(_))),
            "Cannot bind to the requested production archive"
        );
        Ok(service)
    }

    fn connect(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(2))?;
        Ok(db)
    }

    fn watermark(&self, db: &Connection) -> rusqlite::Result<Option<Watermark>> {
        db.query_row(
            "SELECT json_extract(c.state, '$.timeline.clock'),
                    json_extract(c.state, '$.profile.fine_after'),
                    s.snapshot
             FROM offline_preheat_checkpoint c
             JOIN scenario_runs r ON r.id=json_extract(c.state, '$.run')
             JOIN scenario_run_settings s ON s.run=r.id
             WHERE c.id=1 AND r.id=?1 AND r.closed
               AND json_extract(c.state, '$.format')=1
               AND json_extract(s.snapshot, '$.calendar.site_id')=?2
               AND json_extract(c.state, '$.settings.calendar.site_id')=?2",
            params![self.run, self.site],
            |row| {
                let seam = u64::from(row.get::<_, u32>(1)?);
                Ok(Watermark {
                    committed: u64::from(row.get::<_, u32>(0)?),
                    fine_from: if seam == 0 { 0 } else { seam.saturating_add(1) },
                    settings: serde_json::from_str(&row.get::<_, String>(2)?).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?,
                })
            },
        )
        .optional()
    }

    fn describe(&self) -> Value {
        let scope = json!({"limits":[{"dimension":"site","value":self.site,"enforcement":"binding"},
                                      {"dimension":"run","enforcement":"binding"}]});
        let mut card = json!({
            "access_mode":"read_only","time_context_version":1,"object_types":[OBJECT],"event_kinds":[],"actions":[],
            "snapshot_consistency":"per_source","card_version":"1.2",
            "domain":{"id":"mes","label":"制造执行"},
            "source":{"system":"mom-mcp","label":"MOM-MCP","version":env!("CARGO_PKG_VERSION"),
                      "mapping_version":"production-archive-v1"},
            "identifiers":[],
            "operations":[
                {"id":OBSERVE_ARCHIVE,"label":OBSERVE_ARCHIVE_LABEL,
                 "kind":"observe","capability":"production_archive","object_type":OBJECT,
                 "mode":"get","status":"enabled","scope":scope},
                {"id":QUERY,"label":QUERY_LABEL,"kind":"query",
                 "capability":"production_archive","status":"enabled","tool":TOOL,
                 "freshness":{"mode":"snapshot"},"scope":scope,
                 "parameters":[
                     {"name":"from_minute","type":"integer","required":true},
                     {"name":"to_minute","type":"integer","required":true},
                     world::integer_card_param("limit", false, world::LIMIT_MIN, world::PROTOCOL_LIMIT_MAX),
                     {"name":"cursor","type":"string","max_length":CURSOR_LENGTH,"required":false}
                 ],
                 "fields":[
                     {"name":"committed_minute","type":"integer","meaning":"使用的已提交生产分钟","nullable":false},
                     {"name":"series","type":"object","meaning":"按实际采样颗粒度分段的累计合格产出","nullable":false},
                     {"name":"next_cursor","type":"string","meaning":"固定时间窗与提交水位的下一页","nullable":true}
                 ]}
            ]
        });
        let revision: String = Sha256::digest(card.to_string())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        card["card_revision"] = json!(revision);
        json!({"ok":true,"protocol_version":1,"capabilities":card})
    }

    fn observe(&self, args: &Map<String, Value>) -> anyhow::Result<Value> {
        let (id, _) = match world::observe_selection(args, OBJECT) {
            Ok(selection) => selection,
            Err(error) => return Ok(error),
        };
        let Some(mark) = self.watermark(&self.connect()?)? else {
            return Ok(world::fail(
                "NOT_VISIBLE",
                "Production archive is not visible",
            ));
        };
        let as_of = mark.as_of(mark.committed)?;
        let objects: Vec<_> = id
            .is_none_or(|id| id == self.run)
            .then(|| {
                json!({
                    "ref":{"type":OBJECT,"id":self.run},
                    "state":{"committed_minute":mark.committed},
                    "observed_at":as_of
                })
            })
            .into_iter()
            .collect();
        Ok(
            json!({"ok":true,"protocol_version":1,"objects":objects,"as_of":as_of,
            "cursor":null,"consistency":"per_source",
            "time_context":archive_context(&self.run, &mark, mark.committed, json!({"kind":"selection"}))}),
        )
    }

    fn read(&self, args: Value, named: bool) -> anyhow::Result<Value> {
        let invalid = || {
            world::fail(
                "INVALID_ARGUMENT",
                "Invalid archive window or page arguments",
            )
        };
        let Ok(window) = serde_json::from_value::<Window>(args) else {
            return Ok(invalid());
        };
        let limit = window.limit.unwrap_or(world::PROTOCOL_LIMIT_MAX);
        if window.from_minute >= window.to_minute
            || window.to_minute > MAX_MINUTE
            || !(world::LIMIT_MIN..=world::PROTOCOL_LIMIT_MAX).contains(&limit)
        {
            return Ok(invalid());
        }
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        let Some(mark) = self.watermark(&tx)? else {
            return Ok(world::fail(
                "NOT_VISIBLE",
                "Production archive is not visible",
            ));
        };
        if mark.committed >= MAX_MINUTE || mark.fine_from > MAX_MINUTE {
            return Ok(world::fail(
                "WORLD_UNAVAILABLE",
                "Production archive has an invalid watermark",
            ));
        }
        let (request_from, request_to) = (window.from_minute, window.to_minute);
        let (committed, from) = if let Some(cursor) = window.cursor {
            let parsed = (cursor.len() <= CURSOR_LENGTH)
                .then(|| serde_json::from_str::<Cursor>(&cursor).ok())
                .flatten();
            let Some(Cursor(run, start, end, committed, from)) = parsed else {
                return Ok(invalid());
            };
            if run != self.run
                || start != request_from
                || end != request_to
                || committed > mark.committed
                || from <= start
                || from >= end.min(committed + 1)
            {
                return Ok(invalid());
            }
            (committed, from)
        } else {
            (mark.committed, request_from)
        };
        let end = request_to.min(committed + 1).max(from);
        let mut points = Vec::new();
        if from < end {
            let mut statement = tx.prepare(
                "SELECT json_extract(p.value, '$.minute'),
                        p.value -> '$.cumulative_good_parts'
                 FROM offline_preheat_segments s JOIN json_each(s.points) p
                 WHERE s.end>=?1 AND s.start<?2
                   AND json_extract(p.value, '$.minute')>=?1 AND json_extract(p.value, '$.minute')<?2
                 ORDER BY 1 LIMIT ?3",
            )?;
            points = statement
                .query_map(
                    params![from as i64, end as i64, (limit + 1) as i64],
                    |row| {
                        let minute = u64::from(row.get::<_, u32>(0)?);
                        let raw: String = row.get(1)?;
                        let good = raw.parse::<u64>().map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                1,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?;
                        Ok([minute, good])
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }
        let next = (points.len() > limit as usize).then(|| points.pop().expect("extra sample")[0]);
        let page_end = next.unwrap_or(end);
        let cursor = next
            .map(|next| {
                serde_json::to_string(&Cursor(
                    self.run.clone(),
                    request_from,
                    request_to,
                    committed,
                    next,
                ))
            })
            .transpose()?;
        let mut segments = Vec::new();
        for (granularity, start, stop) in [
            ("hour", from, page_end.min(mark.fine_from)),
            ("minute", from.max(mark.fine_from), page_end),
        ] {
            if start < stop {
                segments.push(json!({"granularity":granularity,"from_minute":start,"to_minute":stop,
                    "points":points.iter().filter(|point| (start..stop).contains(&point[0])).collect::<Vec<_>>() }));
            }
        }
        let data = json!({
            "run_id":self.run,"committed_minute":committed,
            "from_minute":from,"to_minute":page_end,"has_more":cursor.is_some(),"next_cursor":cursor,
            "series":{"key":"good_output_cum","label":"累计合格产出","unit":"件","segments":segments}
        });
        if named {
            let as_of = mark.as_of(committed)?;
            Ok(
                json!({"ok":true,"protocol_version":1,"operation":QUERY,"as_of":as_of,
                "time_context":archive_context(&self.run, &mark, committed, json!({"kind":"requested_window",
                    "requested_from_minute":request_from,"requested_to_minute":request_to,
                    "from_minute":from,"covered_to_minute":page_end})),
                "truncated":false,"data":data}),
            )
        } else {
            Ok(data)
        }
    }

    fn invoke(&self, name: &str, args: Map<String, Value>) -> anyhow::Result<Value> {
        match name {
            world::DESCRIBE if args.is_empty() => Ok(self.describe()),
            world::DESCRIBE => Ok(world::fail("INVALID_ARGUMENT", "No arguments expected")),
            world::OBSERVE => self.observe(&args),
            world_analysis::QUERY => {
                if args.len() != 2 || args.get("operation").and_then(Value::as_str) != Some(QUERY) {
                    return Ok(world::fail("INVALID_ARGUMENT", "Invalid archive query"));
                }
                self.read(args.get("arguments").cloned().unwrap_or_default(), true)
            }
            TOOL => self.read(Value::Object(args), false),
            _ => Ok(world::fail(
                "UNSUPPORTED_CAPABILITY",
                "Unknown read-only archive tool",
            )),
        }
    }
}

impl ServerHandler for ArchiveWorld {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mom-mcp", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut archive = Tool::new(TOOL, "Read committed production archive samples by time window",
            json!({"type":"object","additionalProperties":false,"required":["from_minute","to_minute"],
                  "properties":{"from_minute":{"type":"integer","minimum":0},"to_minute":{"type":"integer","minimum":1},
                  "limit":world::limit_schema(world::PROTOCOL_LIMIT_MAX),
                  "cursor":{"type":"string","maxLength":CURSOR_LENGTH}}}).as_object().unwrap().clone());
        archive.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
        Ok(ListToolsResult::with_all_items(vec![
            world::describe_tool(),
            world::observe_tool("Read the bound production archive watermark"),
            world_analysis::query_tool(),
            archive,
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let service = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            service.invoke(&request.name, request.arguments.unwrap_or_default())
        })
        .await
        .map_err(|_| ErrorData::internal_error("Archive worker failed", None))?
        .unwrap_or_else(|_| {
            world::fail("WORLD_UNAVAILABLE", "Production archive could not be read")
        });
        Ok(CallToolResult::structured(result).into())
    }
}
