//! One immutable deployment binding per connection. No fallback or fan-out.
use crate::{
    database_world,
    odoo_world::{OdooWorld, OdooWorldDomain},
    world::{DESCRIBE, OBSERVE, SUBSCRIBE},
};
use clap::ValueEnum;
use mom_mcp::{
    customer_files, evidence, knowledge,
    streamable_http::{self, Options},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
        PaginatedRequestParams, ServerConfig,
    },
    service::RequestContext,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const QUERY: &str = "world.query";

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
            OdooWorldDomain::Erp => &[DESCRIBE, OBSERVE, QUERY],
        };
        launch(
            OdooWorld {
                reader,
                domain: Some(domain),
            },
            self.instance,
            json!({"mode":"per_request"}),
            tools,
            None,
            Extras::default(),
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
        /// Also publish `evidence_pack@1`. Off by default, so existing clients see no new tools.
        #[serde(default)]
        evidence: bool,
        /// What people confirmed about the fields behind the customer's metrics.
        alignment: Option<PathBuf>,
        /// Also publish the business knowledge people confirmed. See `knowledge.rs`.
        knowledge: Option<PathBuf>,
        /// Also publish tables the customer exported by hand. See `customer_files.rs`.
        customer_files: Option<PathBuf>,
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
    /// A customer's database read through a reviewed mapping. See `database_world.rs`.
    Database {
        instance: String,
        database: Database,
        /// The reviewed mapping file.
        mapping: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case", deny_unknown_fields)]
enum Database {
    Sqlite {
        path: PathBuf,
    },
    /// Needs a build with the `odbc` feature.
    Odbc {
        dialect: String,
        /// Name of the environment variable with the ODBC connection string.
        connection_env: String,
    },
}

impl Database {
    fn source(self, mapping: &Path) -> anyhow::Result<mom_database_connector::records::Source> {
        use mom_database_connector::{database, mapping::Mapping, records};
        let mapping = Mapping::load(mapping)?;
        let database = match self {
            Self::Sqlite { path } => database::Database::sqlite(path, records::TIME_LIMIT),
            #[cfg(feature = "odbc")]
            Self::Odbc {
                dialect,
                connection_env,
            } => {
                use mom_database_connector::odbc::Odbc;
                let dialect = serde_json::from_value(json!(dialect))?;
                let connection = std::env::var(&connection_env)
                    .map_err(|_| anyhow::anyhow!("{connection_env} is not set"))?;
                database::Database::Odbc(Odbc::new(
                    dialect,
                    connection,
                    records::TIME_LIMIT,
                    &mapping,
                )?)
            }
            #[cfg(not(feature = "odbc"))]
            Self::Odbc {
                dialect,
                connection_env,
            } => anyhow::bail!(
                "This build cannot read {dialect} through {connection_env}; build with --features odbc"
            ),
        };
        Ok(records::Source::new(mapping, database))
    }
}

/// Checks the mapping of a database binding without serving it.
pub fn check_database(path: PathBuf) -> anyhow::Result<bool> {
    let binding: Binding = serde_json::from_slice(&std::fs::read(path)?)?;
    let Some(Source::Database {
        database, mapping, ..
    }) = binding.mes
    else {
        anyhow::bail!("The binding has no database source");
    };
    database_world::check(&database.source(&mapping)?)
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
            evidence,
            alignment,
            knowledge,
            customer_files,
        } => {
            anyhow::ensure!(
                db.is_file() && settings.is_file() && !run.trim().is_empty(),
                "Missing run binding"
            );
            anyhow::ensure!(
                evidence || alignment.is_none(),
                "Alignment records need evidence packs"
            );
            if let Some(path) = &alignment {
                evidence::alignment::load(path)?;
            }
            if let Some(path) = &knowledge {
                knowledge::load(path)?;
            }
            let files = match &customer_files {
                Some(path) => customer_files::load(path)?,
                None => Vec::new(),
            };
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
                &[DESCRIBE, OBSERVE, SUBSCRIBE, QUERY],
                evidence.then(|| Evidence {
                    store: evidence::Store::new(files.iter().map(customer_files::File::operation)),
                    alignment,
                }),
                Extras {
                    knowledge,
                    customer_files: files.into(),
                },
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
        Source::Database {
            instance,
            database,
            mapping,
        } => {
            launch(
                database_world::open(database.source(&mapping)?)?,
                instance,
                json!({"mode":"per_request"}),
                // Not listed, but a caller is told that there are no events.
                &[DESCRIBE, OBSERVE, SUBSCRIBE, QUERY],
                None,
                Extras::default(),
                http,
            )
            .await
        }
        Source::Snapshot { instance, path } => {
            let (inner, observed) = mom_mcp::analysis_snapshot::work_order_world(path)?;
            launch(
                inner,
                instance,
                json!({"mode":"snapshot","as_of":observed}),
                &[DESCRIBE, QUERY],
                None,
                Extras::default(),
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
    /// Present only when the deployer enabled evidence packs. Shared by all HTTP requests.
    evidence: Option<Evidence>,
    extras: Extras,
}

/// Operations the adapter answers itself, next to those of the bound source.
#[derive(Clone, Default)]
struct Extras {
    /// File with the confirmed business knowledge.
    knowledge: Option<PathBuf>,
    customer_files: Arc<[customer_files::File]>,
}

impl Extras {
    fn declare(&self, card: &mut Value) {
        if self.knowledge.is_some() {
            knowledge::declare(card);
        }
        customer_files::declare(&self.customer_files, card);
    }

    /// `None` leaves the call to the bound source.
    fn answer(&self, call: &Map<String, Value>) -> Option<Value> {
        match &self.knowledge {
            Some(path) if knowledge::requested(call) => Some(knowledge::answer(path, call)),
            _ => customer_files::answer(&self.customer_files, call),
        }
    }
}

#[derive(Clone)]
struct Evidence {
    store: evidence::Store,
    alignment: Option<PathBuf>,
}

impl Evidence {
    /// Read again for every pack, so a new confirmation counts without a restart.
    fn records(&self) -> Vec<evidence::alignment::Record> {
        let Some(path) = &self.alignment else {
            return Vec::new();
        };
        evidence::alignment::load(path).unwrap_or_else(|_| {
            // Without readable records every field is reported as unconfirmed, the safe side.
            eprintln!("The alignment file cannot be read; fields are reported as unconfirmed");
            Vec::new()
        })
    }
}

async fn launch<S: ServerHandler + Clone>(
    inner: S,
    instance: String,
    clock: Value,
    tools: &'static [&'static str],
    evidence: Option<Evidence>,
    extras: Extras,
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
        evidence,
        extras,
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

impl<S: ServerHandler> Adapter<S> {
    /// Adds the public binding to a card and removes what must stay inside the deployment.
    fn publish_card(&self, card: &mut Value) {
        card["binding"] = json!({"id":self.instance,"access":"read_only","time_basis":self.clock});
        // Tells clients which deployment the data came from. A run or snapshot may already
        // name its own origin, which is more precise than the binding. A card without a source keeps none.
        if let Some(source) = card.get_mut("source").and_then(Value::as_object_mut) {
            source
                .entry("instance")
                .or_insert_with(|| json!(self.instance));
        }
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
        self.extras.declare(card);
        if let Some(evidence) = &self.evidence {
            evidence.store.declare(card);
        }
        mom_mcp::mes_world::revise_card(card);
    }

    /// Calls a tool of the bound world and returns its envelope.
    async fn inner_call(
        &self,
        name: &'static str,
        arguments: Map<String, Value>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let request = CallToolRequestParams::new(name).with_arguments(arguments);
        match self.inner.call_tool(request, ctx).await? {
            CallToolResponse::Complete(result) => result.structured_content,
            _ => None,
        }
        .ok_or_else(|| ErrorData::internal_error("The bound world returned no data", None))
    }

    async fn call_evidence(
        &self,
        evidence: &Evidence,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let mut described = self.inner_call(DESCRIBE, Map::new(), ctx.clone()).await?;
        if described["ok"] != true {
            return Ok(evidence::fail(
                "WORLD_UNAVAILABLE",
                "The source is unavailable",
            ));
        }
        let mut card = described["capabilities"].take();
        self.publish_card(&mut card);
        let query = |operation: &'static str, arguments: Map<String, Value>| {
            let mut call = Map::new();
            call.insert("operation".into(), json!(operation));
            call.insert("arguments".into(), Value::Object(arguments));
            let ctx = ctx.clone();
            async move {
                match self.extras.answer(&call) {
                    Some(answer) => Ok(answer),
                    None => self.inner_call(QUERY, call, ctx).await,
                }
            }
        };
        let arguments = request.arguments.unwrap_or_default();
        if request.name == evidence::PREPARE {
            evidence
                .store
                .prepare(arguments, &card, &evidence.records(), query)
                .await
        } else {
            evidence.store.read(arguments, &card, query).await
        }
    }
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
        if self.evidence.is_some() {
            result.tools.extend(evidence::tools());
        }
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if let Some(evidence) = &self.evidence
            && matches!(request.name.as_ref(), evidence::PREPARE | evidence::READ)
        {
            let result = self.call_evidence(evidence, request, ctx).await?;
            return Ok(CallToolResult::structured(result).into());
        }
        if !self.tools.contains(&request.name.as_ref()) {
            return Err(ErrorData::invalid_params("Unknown tool", None));
        }
        if request.name == QUERY
            && let Some(call) = &request.arguments
            && let Some(answer) = self.extras.answer(call)
        {
            return Ok(CallToolResult::structured(answer).into());
        }
        let describe = request.name == DESCRIBE;
        let mut result = self.inner.call_tool(request, ctx).await?;
        if describe
            && let CallToolResponse::Complete(response) = &mut result
            && let Some(data) = response.structured_content.as_mut()
            && data["ok"] == true
        {
            self.publish_card(&mut data["capabilities"]);
            return Ok(CallToolResult::structured(data.take()).into());
        }
        Ok(result)
    }
}
