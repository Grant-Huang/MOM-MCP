//! Fixed-company read-only World Protocol endpoint backed by Odoo.

use std::fmt::Write;

use mom_external_adapter::external_http::{OdooWorldReader, ReadError};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::world::{self, DESCRIBE, OBSERVE, SUBSCRIBE, fail};

const QUERY: &str = "world.query";
const STOCK_POSITION: &str = "read_stock_position";
const MATERIAL_REQUIREMENTS: &str = "material_requirements";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OdooWorldDomain {
    Mes,
    Erp,
}

impl OdooWorldDomain {
    pub fn id(self) -> &'static str {
        match self {
            Self::Mes => "mes",
            Self::Erp => "erp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mes => "制造执行",
            Self::Erp => "企业资源",
        }
    }
}

#[derive(Clone)]
pub struct OdooWorld {
    pub reader: OdooWorldReader,
    pub domain: Option<OdooWorldDomain>,
}

impl ServerHandler for OdooWorld {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mom-mcp", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut tools = vec![
            world::describe_tool(),
            world::observe_tool("Read current work orders in this world."),
        ];
        if self.domain == Some(OdooWorldDomain::Erp) {
            tools.push(query_tool());
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let result = match request.name.as_ref() {
            DESCRIBE if args.is_empty() => self.describe(),
            DESCRIBE => fail("INVALID_ARGUMENT", "no arguments expected"),
            OBSERVE => match world::observe_selection(&args, world::OBJECT_WORK_ORDER) {
                Ok((id, limit)) => self.observe(id, limit).await,
                Err(error) => error,
            },
            QUERY if self.domain == Some(OdooWorldDomain::Erp) => self.query(&args).await,
            SUBSCRIBE => fail(
                "UNSUPPORTED_CAPABILITY",
                "this world does not publish events",
            ),
            _ => return Err(ErrorData::invalid_params("Unknown tool", None)),
        };
        Ok(CallToolResult::structured(result).into())
    }
}

impl OdooWorld {
    fn describe(&self) -> Value {
        let mut capabilities = json!({
            "access_mode": "read_only",
            "object_types": [world::OBJECT_WORK_ORDER],
            "event_kinds": [],
            "snapshot_consistency": "per_source",
            "time_context_version": 1,
            "actions": []
        });
        if let Some(domain) = self.domain {
            capabilities["card_version"] = json!("1.2");
            capabilities["domain"] = json!({"id": domain.id(), "label": domain.label()});
            capabilities["source"] = json!({
                "system": "odoo",
                "label": "Odoo",
                "version": "unknown",
                "mapping_version": "odoo-world-v1"
            });
            capabilities["identifiers"] = json!([]);
            capabilities["operations"] = json!(self.operations(domain));
            let revision: String = Sha256::digest(capabilities.to_string().as_bytes())
                .iter()
                .fold(String::with_capacity(64), |mut out, byte| {
                    let _ = write!(out, "{byte:02x}");
                    out
                });
            capabilities["card_revision"] = json!(revision);
        }
        json!({
            "ok": true,
            "protocol_version": world::PROTOCOL_VERSION,
            "capabilities": capabilities
        })
    }

    fn operations(&self, domain: OdooWorldDomain) -> Vec<Value> {
        let scope = json!({
            "limits": [
                {
                    "dimension": "company",
                    "value": self.reader.company_id().to_string(),
                    "enforcement": "binding"
                },
                {
                    "dimension": "database",
                    "value": self.reader.database(),
                    "enforcement": "binding"
                }
            ]
        });
        let mut operations = vec![
            json!({
                "id": "mes.work_order.observe_get",
                "label": "观察指定工单",
                "kind": "observe",
                "capability": "work_order",
                "object_type": world::OBJECT_WORK_ORDER,
                "mode": "get",
                "status": "enabled",
                "maturity": "prototype",
                "scope": scope
            }),
            json!({
                "id": "mes.work_order.observe_list",
                "label": "观察工单列表",
                "kind": "observe",
                "capability": "work_order",
                "object_type": world::OBJECT_WORK_ORDER,
                "mode": "list",
                "status": "enabled",
                "maturity": "prototype",
                "scope": scope
            }),
        ];
        if domain == OdooWorldDomain::Erp {
            operations.extend([
                json!({
                    "id": STOCK_POSITION,
                    "label": "读取库存行账面与预留",
                    "kind": "query",
                    "capability": "stock_position",
                    "status": "enabled",
                    "maturity": "prototype",
                    "freshness": {"mode": "live"},
                    "scope": scope,
                    "parameters": [{
                        "name": "quant_id",
                        "type": "integer",
                        "required": true,
                        "description": "Odoo stock.quant 记录 ID"
                    }],
                    "fields": [
                        {"name": "quant_id", "type": "integer", "meaning": "库存行 ID", "nullable": false},
                        {"name": "item", "type": "string", "meaning": "物料显示名", "nullable": false},
                        {"name": "location", "type": "string", "meaning": "库位显示名", "nullable": false},
                        {"name": "unit", "type": "string", "meaning": "计量单位显示名", "nullable": false},
                        {"name": "on_hand", "type": "integer", "meaning": "账面数量", "nullable": false},
                        {"name": "reserved", "type": "integer", "meaning": "预留数量", "nullable": false},
                        {
                            "name": "unreserved_on_hand",
                            "type": "string",
                            "meaning": "账面减预留；不含质量冻结等额外约束",
                            "nullable": false
                        }
                    ]
                }),
                json!({
                    "id": MATERIAL_REQUIREMENTS,
                    "label": "读取工单计划用料",
                    "kind": "query",
                    "capability": "material_requirements",
                    "status": "enabled",
                    "maturity": "prototype",
                    "freshness": {"mode": "live"},
                    "scope": scope,
                    "parameters": [
                        {
                            "name": "work_order",
                            "type": "string",
                            "required": true,
                            "max_length": 256,
                            "description": "制造单业务编号"
                        },
                        {
                            "name": "move_id",
                            "type": "integer",
                            "required": true,
                            "description": "原料 stock.move 记录 ID"
                        }
                    ],
                    "fields": [
                        {"name": "work_order", "type": "string", "meaning": "制造单业务编号", "nullable": false},
                        {"name": "move_id", "type": "integer", "meaning": "原料移动 ID", "nullable": false},
                        {"name": "material", "type": "string", "meaning": "物料显示名", "nullable": false},
                        {"name": "location", "type": "string", "meaning": "取料库位显示名", "nullable": false},
                        {"name": "unit", "type": "string", "meaning": "计划单位显示名", "nullable": false},
                        {
                            "name": "required",
                            "type": "integer",
                            "meaning": "计划需求数量，尚未扣除已领用量",
                            "nullable": false
                        },
                        {
                            "name": "available",
                            "type": "integer",
                            "meaning": "同范围可发量",
                            "nullable": true,
                            "null_means": "缺少同范围可发证据，不估算"
                        }
                    ]
                }),
            ]);
        }
        operations
    }

    async fn observe(&self, id: Option<&str>, limit: usize) -> Value {
        let orders = match self.reader.read_orders(id, limit).await {
            Ok(orders) => orders,
            Err(ReadError::InvalidBinding) => {
                return fail("INVALID_ARGUMENT", "invalid work order selection");
            }
            Err(ReadError::Unauthorized) => {
                return fail("ACCESS_DENIED", "work orders are not accessible");
            }
            Err(ReadError::InvalidResponse | ReadError::UnexpectedRecord) => {
                return fail("INVALID_SOURCE_RESPONSE", "work order response is invalid");
            }
            Err(_) => return fail("WORLD_UNAVAILABLE", "work order source is not available"),
        };
        let observed_at = world::now_rfc3339();
        let objects: Vec<_> = orders
            .into_iter()
            .map(|order| {
                json!({
                    "ref": {"type": world::OBJECT_WORK_ORDER, "id": order.number},
                    "state": {
                        "work_order": order.number,
                        "status": order.status,
                        "product_name": order.product_name,
                    },
                    "observed_at": observed_at,
                })
            })
            .collect();
        json!({
            "ok": true, "protocol_version": world::PROTOCOL_VERSION,
            "objects": objects, "as_of": observed_at, "cursor": null, "consistency": "per_source",
            "time_context": mom_mcp::mes_world::source_time_context("live_source", &json!(observed_at), &Value::Null, "captured")
        })
    }

    async fn query(&self, args: &Map<String, Value>) -> Value {
        let invalid = || query_fail("INVALID_ARGUMENT", "Invalid operation or arguments");
        let Some(operation) = args
            .get("operation")
            .and_then(Value::as_str)
            .filter(|_| args.len() == 2)
        else {
            return invalid();
        };
        let Some(arguments) = args.get("arguments") else {
            return invalid();
        };
        let data = match operation {
            STOCK_POSITION => {
                let Ok(args) = serde_json::from_value::<StockArgs>(arguments.clone()) else {
                    return invalid();
                };
                match self.reader.read_stock_position(args.quant_id).await {
                    Ok(position) => json!({
                        "quant_id": position.quant_id,
                        "item": position.item,
                        "location": position.location,
                        "unit": position.unit,
                        "on_hand": position.on_hand,
                        "reserved": position.reserved,
                        "unreserved_on_hand": (i128::from(position.on_hand)
                            - i128::from(position.reserved))
                            .to_string()
                    }),
                    Err(ReadError::InvalidBinding) => return invalid(),
                    Err(ReadError::NotVisible | ReadError::Unauthorized) => {
                        return query_fail("NOT_VISIBLE", "Stock position is not visible");
                    }
                    Err(ReadError::InvalidResponse | ReadError::UnexpectedRecord) => {
                        return query_fail(
                            "INVALID_SOURCE_RESPONSE",
                            "Stock position response is invalid",
                        );
                    }
                    Err(_) => {
                        return query_fail(
                            "WORLD_UNAVAILABLE",
                            "Stock position source is not available",
                        );
                    }
                }
            }
            MATERIAL_REQUIREMENTS => {
                let Ok(args) = serde_json::from_value::<MaterialArgs>(arguments.clone()) else {
                    return invalid();
                };
                match self
                    .reader
                    .read_material_requirement(&args.work_order, args.move_id)
                    .await
                {
                    Ok(requirement) => json!({
                        "work_order": requirement.work_order,
                        "move_id": requirement.move_id,
                        "material": requirement.material,
                        "location": requirement.location,
                        "unit": requirement.unit,
                        "required": requirement.required,
                        "available": Value::Null
                    }),
                    Err(ReadError::InvalidBinding) => return invalid(),
                    Err(ReadError::NotVisible | ReadError::Unauthorized) => {
                        return query_fail("NOT_VISIBLE", "Material requirement is not visible");
                    }
                    Err(ReadError::InvalidResponse | ReadError::UnexpectedRecord) => {
                        return query_fail(
                            "INVALID_SOURCE_RESPONSE",
                            "Material requirement response is invalid",
                        );
                    }
                    Err(_) => {
                        return query_fail(
                            "WORLD_UNAVAILABLE",
                            "Material requirement source is not available",
                        );
                    }
                }
            }
            _ => return invalid(),
        };
        let captured_at = json!(world::now_rfc3339());
        let result = json!({
            "ok": true,
            "protocol_version": world::PROTOCOL_VERSION,
            "operation": operation,
            "as_of": captured_at,
            "time_context": mom_mcp::mes_world::source_time_context("live_source", &captured_at, &Value::Null, "captured"),
            "data": data,
            "truncated": false
        });
        match serde_json::to_vec(&result) {
            Ok(bytes) if bytes.len() <= MAX_RESPONSE_BYTES => result,
            _ => query_fail("WORLD_UNAVAILABLE", "The result exceeds its size limit"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StockArgs {
    quant_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaterialArgs {
    work_order: String,
    move_id: u64,
}

fn query_fail(code: &str, message: &str) -> Value {
    json!({
        "ok": false,
        "protocol_version": world::PROTOCOL_VERSION,
        "code": code,
        "message": message
    })
}

fn query_tool() -> Tool {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["operation", "arguments"],
        "properties": {
            "operation": {"type": "string", "maxLength": 120},
            "arguments": {"type": "object"}
        }
    });
    let mut tool = Tool::new(
        QUERY,
        "Run a named read-only ERP query from the capability card.",
        schema.as_object().unwrap().clone(),
    );
    tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
    tool
}
