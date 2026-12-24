use std::{path::PathBuf, time::Duration};

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use crate::catalog::ScenarioAccess;

/// 等待写锁的上限。写事务先取锁再改数据，SQLite 等锁不排队；
/// 磁盘慢、多个请求连续写时，两秒不够，会把正常请求变成 `database is locked`。
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Probe {
    db: PathBuf,
    response_delay_ms: u64,
    scenarios: Option<(crate::scenario::Scenarios, ScenarioAccess)>,
    /// 世界协议模式：只暴露已绑定的 world.* 工具
    world: Option<crate::world::World>,
}

impl Probe {
    pub fn new(
        db: PathBuf,
        response_delay_ms: u64,
        access: Option<ScenarioAccess>,
        production: Option<crate::production_settings::Source>,
        world_read_run: Option<String>,
        quality_reads: bool,
    ) -> anyhow::Result<Self> {
        let scenarios = access
            .map(|access| {
                crate::scenario::Scenarios::new(db.clone(), production)
                    .and_then(|scenarios| scenarios.bind_read_only_run(world_read_run))
                    .map(|scenarios| (scenarios.with_quality_reads(quality_reads), access))
            })
            .transpose()?;
        let probe = Self {
            scenarios,
            world: None,
            db,
            response_delay_ms,
        };
        probe.connect()?.execute(
            "CREATE TABLE IF NOT EXISTS writes (key TEXT PRIMARY KEY, value INTEGER NOT NULL)",
            [],
        )?;
        Ok(probe)
    }

    /// Serve a single bound run using the configured World Protocol tool surface.
    pub fn world(
        db: PathBuf,
        production: Option<crate::production_settings::Source>,
        run: String,
        equipment: bool,
        desktops: Option<mom_mcp::mes_world::DesktopDomains>,
    ) -> anyhow::Result<Self> {
        let scenarios = crate::scenario::Scenarios::new(db.clone(), production)?;
        let reference_scope = desktops
            .map(|_| mom_mcp::mes_world::ReferenceScope::run(&db, &run))
            .transpose()?;
        Ok(Self {
            scenarios: None,
            world: Some(crate::world::World::new(
                scenarios,
                run,
                equipment,
                reference_scope,
                desktops.unwrap_or_default(),
            )?),
            db,
            response_delay_ms: 0,
        })
    }

    fn connect(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open(&self.db)?;
        db.busy_timeout(BUSY_TIMEOUT)?;
        Ok(db)
    }

    fn run(&self, name: &str, args: Map<String, Value>) -> rusqlite::Result<(Value, bool)> {
        let mut db = self.connect()?;
        if name == "get_probe" {
            let (revision, value) = current(&db)?;
            let code = if args.is_empty() {
                "OK"
            } else {
                "INVALID_ARGUMENT"
            };
            return Ok((result(code, revision, value), false));
        }

        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (revision, existing) = current(&tx)?;
        let value = args.get("value").and_then(Value::as_i64);
        let key = args
            .get("idempotency_key")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty() && key.chars().count() <= 128);
        let (Some(value), Some(key)) = (value, key) else {
            return Ok((result("INVALID_ARGUMENT", revision, existing), false));
        };
        if args.len() != 2 {
            return Ok((result("INVALID_ARGUMENT", revision, existing), false));
        }
        if !(0..=100).contains(&value) {
            return Ok((result("VALUE_OUT_OF_RANGE", revision, existing), false));
        }
        let previous = tx
            .query_row(
                "SELECT rowid, value FROM writes WHERE key = ?",
                [key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        if let Some((saved_revision, saved_value)) = previous {
            return Ok((
                if saved_value == value {
                    result("OK", saved_revision, saved_value)
                } else {
                    result("IDEMPOTENCY_CONFLICT", revision, existing)
                },
                false,
            ));
        }
        tx.execute("INSERT INTO writes VALUES (?, ?)", params![key, value])?;
        let revision = tx.last_insert_rowid();
        tx.commit()?;
        Ok((result("OK", revision, value), true))
    }
}

fn current(db: &Connection) -> rusqlite::Result<(i64, i64)> {
    Ok(db
        .query_row(
            "SELECT rowid, value FROM writes ORDER BY rowid DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_default())
}

fn result(code: &str, revision: i64, value: i64) -> Value {
    json!({"ok": code == "OK", "code": code, "revision": revision, "value": value})
}

impl ServerHandler for Probe {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mom-mcp", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if let Some(world) = &self.world {
            return Ok(ListToolsResult::with_all_items(world.tools()));
        }
        if let Some((scenarios, access)) = &self.scenarios {
            return Ok(ListToolsResult::with_all_items(crate::catalog::tools(
                *access,
                scenarios.has_read_only_binding(),
                scenarios.has_quality_reads(),
            )));
        }
        let output = json!({"type":"object","required":["ok","code","revision","value"],"properties":{
            "ok":{"type":"boolean"},"code":{"enum":["OK","INVALID_ARGUMENT","VALUE_OUT_OF_RANGE","IDEMPOTENCY_CONFLICT"]},
            "revision":{"type":"integer"},"value":{"type":"integer"}
        }});
        let tools = [
            (
                "get_probe",
                "Read the synthetic value and revision.",
                json!({"type":"object","additionalProperties":false}),
                true,
            ),
            (
                "set_probe",
                "Set a synthetic value from 0 to 100 with a stable key.",
                json!({"type":"object","additionalProperties":false,
                "properties":{"value":{"type":"integer"},"idempotency_key":{"type":"string"}}}),
                false,
            ),
        ]
        .map(|(name, description, input, read_only)| {
            let mut tool = Tool::new(name, description, input.as_object().unwrap().clone());
            tool.output_schema = Some(output.as_object().unwrap().clone().into());
            tool.annotations = Some(
                ToolAnnotations::new()
                    .read_only(read_only)
                    .destructive(false)
                    .idempotent(true),
            );
            tool
        });
        Ok(ListToolsResult::with_all_items(tools.to_vec()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if let Some(world) = self.world.clone() {
            if !world.is_world_tool(&request.name) {
                return Err(ErrorData::invalid_params("Unknown tool", None));
            }
            let result = tokio::task::spawn_blocking(move || {
                world.invoke(&request.name, request.arguments.unwrap_or_default())
            })
            .await
            .map_err(|_| ErrorData::internal_error("World worker failed", None))?
            .map_err(|_| ErrorData::internal_error("World operation failed", None))?;
            return Ok(CallToolResult::structured(result).into());
        }
        if self.scenarios.is_some() || !matches!(request.name.as_ref(), "get_probe" | "set_probe") {
            let Some((scenarios, access)) = self.scenarios.clone() else {
                return Err(ErrorData::invalid_params("Unknown tool", None));
            };
            let result = tokio::task::spawn_blocking(move || {
                scenarios.invoke(&request.name, request.arguments.unwrap_or_default(), access)
            })
            .await
            .map_err(|_| ErrorData::internal_error("Scenario worker failed", None))?
            .map_err(|_| ErrorData::internal_error("Scenario operation failed", None))?;
            return Ok(CallToolResult::structured(result).into());
        }
        let probe = self.clone();
        let (value, inserted) = tokio::task::spawn_blocking(move || {
            probe.run(&request.name, request.arguments.unwrap_or_default())
        })
        .await
        .map_err(|_| ErrorData::internal_error("Probe worker failed", None))?
        .map_err(|_| ErrorData::internal_error("Probe database operation failed", None))?;
        if inserted && self.response_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.response_delay_ms)).await;
        }
        Ok(CallToolResult::structured(value).into())
    }
}
