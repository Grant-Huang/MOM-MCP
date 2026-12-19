//! One immutable deployment binding per connection. No fallback or fan-out.
use crate::{
    odoo_world::{OdooWorld, OdooWorldDomain},
    world::{DESCRIBE, OBSERVE, SUBSCRIBE},
};
use clap::ValueEnum;
use mom_mcp::streamable_http::{self, Options};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
        PaginatedRequestParams, ServerConfig,
    },
    service::RequestContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    mes: Option<Source>,
    erp: Option<OdooBinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OdooBinding {
    instance: String,
    url: String,
    database: String,
    company_id: u64,
    token_env: String,
}

impl OdooBinding {
    async fn serve(self, domain: OdooWorldDomain, http: Options) -> anyhow::Result<()> {
        let reader = mom_external_adapter::external_http::OdooWorldReader::new(
            &self.url,
            self.database,
            std::env::var(self.token_env)?,
            self.company_id,
        )
        .map_err(|_| anyhow::anyhow!("Invalid Odoo binding"))?;
        let tools: &[_] = match domain {
            OdooWorldDomain::Mes => &[DESCRIBE, OBSERVE],
            OdooWorldDomain::Erp => &[DESCRIBE, OBSERVE, "world.query"],
        };
        launch(
            OdooWorld {
                reader,
                domain: Some(domain),
            },
            self.instance,
            json!({"mode":"per_request"}),
            tools,
            http,
        )
        .await
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Run {
        instance: String,
        db: PathBuf,
        run: String,
        site: String,
        settings: PathBuf,
        #[serde(default)]
        desktops: mom_mcp::mes_world::DesktopDomains,
    },
    Odoo {
        instance: String,
        url: String,
        database: String,
        company_id: u64,
        token_env: String,
    },
    Snapshot {
        instance: String,
        path: PathBuf,
    },
}

pub async fn serve(path: PathBuf, http: Options) -> anyhow::Result<()> {
    let binding: Binding = serde_json::from_slice(&std::fs::read(path)?)?;
    let source = match (binding.mes, binding.erp) {
        (Some(source), None) => source,
        (None, Some(source)) => return source.serve(OdooWorldDomain::Erp, http).await,
        _ => anyhow::bail!("Exactly one business domain must be bound"),
    };
    match source {
        Source::Run {
            instance,
            db,
            run,
            site,
            settings,
            desktops,
        } => {
            anyhow::ensure!(
                db.is_file() && settings.is_file() && !run.trim().is_empty(),
                "Missing run binding"
            );
            let source = crate::production_settings::Source {
                site: crate::settings::Site::from_str(&site, false).map_err(anyhow::Error::msg)?,
                db: settings,
                // Only used when creating runs. Reads use the frozen origin.
                start: chrono::DateTime::UNIX_EPOCH,
                explicit_anchor: false,
                tzdb_dir: None,
                tzdb_version: None,
                derived_from: None,
            };
            let inner = crate::probe::Probe::world(db, Some(source), run, true, Some(desktops))?;
            launch(
                inner,
                instance,
                json!({"mode":"run_virtual_minute"}),
                &[DESCRIBE, OBSERVE, SUBSCRIBE, "world.query"],
                http,
            )
            .await
        }
        Source::Odoo {
            instance,
            url,
            database,
            company_id,
            token_env,
        } => {
            OdooBinding {
                instance,
                url,
                database,
                company_id,
                token_env,
            }
            .serve(OdooWorldDomain::Mes, http)
            .await
        }
        Source::Snapshot { instance, path } => {
            let (inner, observed) = mom_mcp::analysis_snapshot::work_order_world(path)?;
            launch(
                inner,
                instance,
                json!({"mode":"snapshot","as_of":observed}),
                &[DESCRIBE, "world.query"],
                http,
            )
            .await
        }
    }
}

#[derive(Clone)]
struct Adapter<S> {
    inner: S,
    instance: String,
    clock: Value,
    tools: &'static [&'static str],
}

async fn launch<S: ServerHandler + Clone>(
    inner: S,
    instance: String,
    clock: Value,
    tools: &'static [&'static str],
    http: Options,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        (1..=64).contains(&instance.len())
            && instance
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "Invalid public binding ID"
    );
    let service = Adapter {
        inner,
        instance,
        clock,
        tools,
    };
    if let Some(listen) = http.http_listen {
        return streamable_http::serve(service, listen, http).await;
    }
    service
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

impl<S: ServerHandler> ServerHandler for Adapter<S> {
    fn get_info(&self) -> ServerConfig {
        self.inner.get_info()
    }
    async fn list_tools(
        &self,
        p: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = self.inner.list_tools(p, ctx).await?;
        result
            .tools
            .retain(|t| self.tools.contains(&t.name.as_ref()));
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.tools.contains(&request.name.as_ref()) {
            return Err(ErrorData::invalid_params("Unknown tool", None));
        }
        let describe = request.name == DESCRIBE;
        let mut result = self.inner.call_tool(request, ctx).await?;
        if describe
            && let CallToolResponse::Complete(response) = &mut result
            && let Some(data) = response.structured_content.as_mut()
            && data["ok"] == true
        {
            let card = &mut data["capabilities"];
            card["binding"] =
                json!({"id":self.instance,"access":"read_only","time_basis":self.clock});
            for operation in card["operations"].as_array_mut().unwrap() {
                if let Some(op) = operation.as_object_mut() {
                    op.remove("tool");
                    if let Some(limits) = op
                        .get_mut("scope")
                        .and_then(|scope| scope.get_mut("limits"))
                        .and_then(Value::as_array_mut)
                    {
                        for limit in limits {
                            if matches!(limit["dimension"].as_str(), Some("database" | "company"))
                                && let Some(fields) = limit.as_object_mut()
                            {
                                fields.remove("value");
                            }
                        }
                    }
                }
            }
            mom_mcp::mes_world::revise_card(card);
            return Ok(CallToolResult::structured(data.take()).into());
        }
        Ok(result)
    }
}
