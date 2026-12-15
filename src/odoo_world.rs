//! Fixed-company read-only World Protocol endpoint backed by Odoo.

use mom_external_adapter::external_http::{OdooWorldReader, ReadError};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
};
use serde_json::{Value, json};

use crate::world::{self, DESCRIBE, OBSERVE, SUBSCRIBE, fail};

pub struct OdooWorld(pub OdooWorldReader);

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
        Ok(ListToolsResult::with_all_items(vec![
            world::describe_tool(),
            world::observe_tool("Read current work orders in this world."),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let result = match request.name.as_ref() {
            DESCRIBE if args.is_empty() => json!({
                "ok": true, "protocol_version": world::PROTOCOL_VERSION,
                "capabilities": {
                    "access_mode": "read_only", "object_types": [world::OBJECT_WORK_ORDER],
                    "event_kinds": [], "snapshot_consistency": "per_source", "actions": []
                }
            }),
            DESCRIBE => fail("INVALID_ARGUMENT", "no arguments expected"),
            OBSERVE => match world::observe_selection(&args, world::OBJECT_WORK_ORDER) {
                Ok((id, limit)) => self.observe(id, limit).await,
                Err(error) => error,
            },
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
    async fn observe(&self, id: Option<&str>, limit: usize) -> Value {
        let orders = match self.0.read_orders(id, limit).await {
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
        let objects: Vec<_> = orders.into_iter().map(|order| json!({
            "ref": {"type": world::OBJECT_WORK_ORDER, "id": order.number},
            "state": {
                "work_order": order.number, "status": order.status, "product_name": order.product_name,
            },
            "observed_at": observed_at,
        })).collect();
        json!({
            "ok": true, "protocol_version": world::PROTOCOL_VERSION,
            "objects": objects, "as_of": observed_at, "cursor": null, "consistency": "per_source"
        })
    }
}
