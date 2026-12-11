//! Offline MCP candidate. A trusted launcher supplies one already scoped, redacted snapshot.
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use clap::Parser;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MATERIAL: &str = "read_material_readiness";
const LOT: &str = "read_batch_impact";
const EQUIPMENT: &str = "read_equipment_efficiency";

#[derive(Parser)]
struct Args {
    /// One authorized business snapshot to serve over standard input/output.
    snapshot: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    source: String,
    site: String,
    observed_at: chrono::DateTime<chrono::FixedOffset>,
    material: BTreeMap<String, Material>,
    lots: BTreeMap<String, Lot>,
    equipment: BTreeMap<String, Equipment>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Material {
    work_order: String,
    material: String,
    location: String,
    unit: String,
    required: u64,
    /// Free to issue in the same stock scope, after holds and reservations.
    available: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lot {
    material: String,
    status: String,
    booked_quantity: u64,
    issuable_quantity: Option<u64>,
    unit: String,
    /// Null indicates that the source did not supply complete order lineage.
    affected_work_orders: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Equipment {
    resource: String,
    scope: ResourceScope,
    from: chrono::DateTime<chrono::FixedOffset>,
    until: chrono::DateTime<chrono::FixedOffset>,
    planned_seconds: Option<u64>,
    running_seconds: Option<u64>,
    ideal_seconds_per_piece: Option<u64>,
    total_pieces: Option<u64>,
    good_pieces: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ResourceScope {
    Equipment,
    Line,
}

impl Equipment {
    fn figures(&self) -> Value {
        let ratio = |part: Option<u64>, whole: Option<u64>| {
            let (part, whole) = (part?, whole?);
            (whole > 0 && part <= whole).then(|| part as f64 / whole as f64)
        };
        // Denominators and input counts describe the same asset and time window.
        let length = (self.until - self.from).num_seconds();
        let fits = |seconds| i64::try_from(seconds).is_ok_and(|seconds| seconds <= length);
        let valid_plan = self.planned_seconds.is_none_or(fits);
        let valid_runtime = self.running_seconds.is_none_or(|span| {
            fits(span) && self.planned_seconds.is_none_or(|planned| span <= planned)
        });
        let availability = (valid_plan && valid_runtime)
            .then(|| ratio(self.running_seconds, self.planned_seconds))
            .flatten();
        let ideal_runtime = self
            .ideal_seconds_per_piece
            .filter(|&seconds| seconds > 0)
            .zip(self.total_pieces)
            .and_then(|(seconds, pieces)| seconds.checked_mul(pieces));
        let performance = valid_runtime
            .then(|| ratio(ideal_runtime, self.running_seconds))
            .flatten();
        let quality = ratio(self.good_pieces, self.total_pieces);
        let oee = availability
            .zip(performance)
            .zip(quality)
            .map(|((a, p), q)| a * p * q);
        json!({"availability":availability,"performance":performance,"quality":quality,"oee":oee})
    }
}

#[derive(Clone)]
struct Analysis(Arc<Snapshot>);

impl Analysis {
    fn load(snapshot: &[u8]) -> anyhow::Result<Self> {
        let data: Snapshot = serde_json::from_slice(snapshot)?;
        anyhow::ensure!(
            !data.site.trim().is_empty() && !data.source.trim().is_empty(),
            "Missing site or source"
        );
        anyhow::ensure!(
            data.equipment
                .values()
                .all(|window| window.from < window.until && window.until <= data.observed_at),
            "Invalid or unclosed production window"
        );
        Ok(Self(Arc::new(data)))
    }

    fn read(&self, name: &str, reference: &str) -> Option<Value> {
        let data = &self.0;
        let evidence = match name {
            MATERIAL => {
                let material = data.material.get(reference)?;
                let shortage = material
                    .available
                    .map(|available| material.required.saturating_sub(available));
                let coverage = match shortage {
                    None => "unknown",
                    Some(0) => "covered",
                    Some(_) => "short",
                };
                json!({"material":material,"shortage":shortage,"coverage":coverage})
            }
            LOT => json!({"batch":data.lots.get(reference)?}),
            EQUIPMENT => {
                let window = data.equipment.get(reference)?;
                json!({"window":window,"ratios":window.figures()})
            }
            _ => return None,
        };
        Some(
            json!({"reference":reference,"site":data.site,"source":data.source,
            "observed_at":data.observed_at,"evidence":evidence}),
        )
    }
}

impl ServerHandler for Analysis {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("manufacturing-analysis", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let input = json!({"type":"object","additionalProperties":false,"required":["reference"],
            "properties":{"reference":{"type":"string","minLength":1,"maxLength":128}}});
        let tools = [
            (
                MATERIAL,
                "Read material required, available and short for one work order and location.",
            ),
            (
                LOT,
                "Read a material batch's status, issuable quantity and affected work orders.",
            ),
            (
                EQUIPMENT,
                "Read the inputs and ratios for a production window on one line or equipment.",
            ),
        ]
        .into_iter()
        .map(|(name, description)| {
            let mut tool = Tool::new(name, description, input.as_object().unwrap().clone());
            tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
            tool
        })
        .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !matches!(request.name.as_ref(), MATERIAL | LOT | EQUIPMENT) {
            return Err(ErrorData::invalid_params("Unknown tool", None));
        }
        let args = request.arguments.unwrap_or_default();
        let reference = args
            .get("reference")
            .and_then(Value::as_str)
            .filter(|value| {
                args.len() == 1 && !value.trim().is_empty() && value.chars().count() <= 128
            })
            .ok_or_else(|| {
                ErrorData::invalid_params("A single production reference is required", None)
            })?;
        let result = self.read(&request.name, reference).unwrap_or_else(
            || json!({"code":"NOT_VISIBLE","message":"Production record is not visible"}),
        );
        Ok(CallToolResult::structured(result).into())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let snapshot = std::fs::read(Args::parse().snapshot)?;
    Analysis::load(&snapshot)?
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &[u8] = include_bytes!("../fixtures/analysis-snapshot.json");

    #[test]
    fn preserves_zero_stock_and_unknown_availability() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        for (reference, shortage, coverage) in [
            ("NEED-101", json!(40), "short"),
            ("NEED-102", json!(30), "short"),
            ("NEED-103", json!(0), "covered"),
            ("NEED-104", Value::Null, "unknown"),
        ] {
            let result = analysis.read(MATERIAL, reference).unwrap();
            assert_eq!(result["evidence"]["shortage"], shortage);
            assert_eq!(result["evidence"]["coverage"], coverage);
        }
    }

    #[test]
    fn keeps_booked_stock_distinct_from_issuable_stock_and_lineage() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let batch = |reference| analysis.read(LOT, reference).unwrap()["evidence"]["batch"].clone();
        assert_eq!(batch("LOT-A")["booked_quantity"], 120);
        assert_eq!(batch("LOT-A")["issuable_quantity"], 0);
        assert_eq!(
            batch("LOT-A")["affected_work_orders"],
            json!(["WO-101", "WO-102"])
        );
        assert_eq!(batch("LOT-B")["affected_work_orders"], json!([]));
        assert_eq!(batch("LOT-C")["affected_work_orders"], Value::Null);
        assert!(analysis.read(LOT, "another-site:LOT-A").is_none());
    }

    #[test]
    fn computes_oee_only_with_complete_consistent_denominators() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let ratios =
            |reference| analysis.read(EQUIPMENT, reference).unwrap()["evidence"]["ratios"].clone();
        let complete = ratios("MILL-01-DAY");
        assert_eq!(complete["availability"], 0.8);
        assert_eq!(complete["quality"], 0.95);
        assert!((complete["oee"].as_f64().unwrap() - 19.0 / 30.0).abs() < 1e-12);
        assert_eq!(ratios("MILL-02-DAY")["performance"], Value::Null);
        assert_eq!(ratios("MILL-02-DAY")["oee"], Value::Null);
        assert_eq!(ratios("MILL-03-DAY")["availability"], 0.0);
        assert_eq!(ratios("MILL-03-DAY")["oee"], Value::Null);

        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        snapshot["equipment"]["MILL-01-DAY"]["good_pieces"] = json!(101);
        let analysis = Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let ratios = &analysis.read(EQUIPMENT, "MILL-01-DAY").unwrap()["evidence"]["ratios"];
        assert_eq!(ratios["quality"], Value::Null);
        assert_eq!(ratios["oee"], Value::Null);
        snapshot["equipment"]["MILL-01-DAY"]["until"] = json!("2030-01-01T17:00:00+08:00");
        assert!(Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).is_err());
    }

    #[test]
    fn rejects_runtime_longer_than_the_window_or_planned_time() {
        for (planned, running) in [(Value::Null, 30000), (json!(27000), 28000)] {
            let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
            let window = &mut snapshot["equipment"]["MILL-01-DAY"];
            window["planned_seconds"] = planned;
            window["running_seconds"] = json!(running);
            let analysis = Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
            let ratios = &analysis.read(EQUIPMENT, "MILL-01-DAY").unwrap()["evidence"]["ratios"];
            assert_eq!(ratios["performance"], Value::Null);
            assert_eq!(ratios["oee"], Value::Null);
        }
    }

    #[tokio::test]
    async fn discovers_only_read_tools_and_rejects_scope_overrides() {
        use rmcp::transport::async_rw::AsyncRwTransport;
        let (server, client) = tokio::io::duplex(4096);
        let (server_in, server_out) = tokio::io::split(server);
        let (client_in, client_out) = tokio::io::split(client);
        let (server, client) = tokio::join!(
            Analysis::load(SNAPSHOT)
                .unwrap()
                .serve(AsyncRwTransport::new(server_in, server_out)),
            ().serve(AsyncRwTransport::new(client_in, client_out)),
        );
        let server = server.unwrap();
        let client = client.unwrap();
        let listed = client.peer().list_tools(None).await.unwrap();
        assert_eq!(
            listed
                .tools
                .iter()
                .map(|tool| tool.name.as_ref())
                .collect::<Vec<_>>(),
            [MATERIAL, LOT, EQUIPMENT]
        );
        assert!(listed.tools.iter().all(|tool| {
            tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true)
        }));
        let read = |name: &str, args: Value| {
            client.peer().call_tool(
                CallToolRequestParams::new(name.to_owned())
                    .with_arguments(args.as_object().unwrap().clone()),
            )
        };
        let known = read(MATERIAL, json!({"reference":"NEED-102"}))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(known["evidence"]["shortage"], 30);
        let hidden = read(LOT, json!({"reference":"other-site:LOT-A"}))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(hidden["code"], "NOT_VISIBLE");
        assert!(
            read(LOT, json!({"reference":"LOT-A","site":"other-site"}))
                .await
                .is_err()
        );
        assert!(
            read("release_batch", json!({"reference":"LOT-A"}))
                .await
                .is_err()
        );
        client.cancel().await.unwrap();
        server.waiting().await.unwrap();
    }
}
