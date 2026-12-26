mod archive_world;
mod assembly;
mod bom;
mod catalog;
mod database_world;
mod energy_efficiency;
mod equipment_analysis;
mod equipment_facts;
mod equipment_losses;
mod fabrication;
mod finished_output;
mod genealogy;
mod inventory;
mod inventory_operations;
mod items;
mod lean_analysis;
mod lean_value_stream;
mod lot_genealogy;
mod lot_quality;
mod mes;
mod odoo_world;
mod operation_reversals;
mod operations;
mod planning;
mod planning_facts;
mod probe;
mod process_sampling;
mod process_series;
mod product_mix;
mod production_flow;
mod production_settings;
mod quality;
mod quality_analysis;
mod quality_facts;
mod quality_measurements;
mod quality_spc;
mod quality_yield;
mod receipt_reversals;
mod reconciliation;
mod reservations;
mod routes;
mod run_control;
mod run_snapshots;
mod scenario;
mod settings;
mod settings_drafts;
mod settings_structure;
mod settings_versions;
mod shift_attainment;
mod shift_capacity;
mod simulation;
mod smt;
mod snapshots;
mod stock_policy;
mod transfers;
mod warehouse;
mod warehouse_calendar;
mod web;
mod wip;
mod work_order_stage_facts;
mod world;
mod world_adapter;
mod world_analysis;
mod world_catalog;
mod world_clock;
mod world_time;

use clap::{Parser, Subcommand};
use rmcp::ServiceExt;
use std::path::PathBuf;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum WorldDomainArg {
    Mes,
    Erp,
}

impl From<WorldDomainArg> for odoo_world::OdooWorldDomain {
    fn from(value: WorldDomainArg) -> Self {
        match value {
            WorldDomainArg::Mes => Self::Mes,
            WorldDomainArg::Erp => Self::Erp,
        }
    }
}

#[derive(clap::Args)]
struct DesktopArgs {
    #[arg(long = "world-equipment-analysis", requires = "db")]
    equipment: bool,
    #[arg(long = "world-quality-analysis", requires = "db")]
    quality: bool,
    #[arg(long = "world-warehouse-analysis", requires = "db")]
    warehouse: bool,
    #[arg(long = "world-planning-analysis", requires = "db")]
    planning: bool,
    #[arg(long = "world-lean-analysis", requires = "db")]
    lean: bool,
    /// Publish lean value-stream, takt and bottleneck reads.
    #[arg(long = "world-lean-value-stream", requires = "db")]
    lean_value_stream: bool,
    /// Publish shift attainment, capacity load and delivery deviation reads.
    #[arg(long = "world-shift-attainment", requires = "db")]
    shift_attainment: bool,
    /// Publish equipment OEE loss and reliability reads.
    #[arg(long = "world-equipment-losses", requires = "db")]
    equipment_losses: bool,
    /// Publish defect Pareto, DPU, DPMO and rolled throughput yield reads.
    #[arg(long = "world-quality-yield", requires = "db")]
    quality_yield: bool,
    /// Publish inventory turnover, ABC/XYZ, idle stock and shortage reads.
    #[arg(long = "world-inventory-operations", requires = "db")]
    inventory_operations: bool,
    /// Publish continuous measurement series, specification segments and Gage R&R.
    #[arg(long = "world-quality-measurements", requires = "db")]
    quality_measurements: bool,
    /// Publish process series, alarm intervals and inspection association.
    #[arg(long = "world-process-series", requires = "db")]
    process_series: bool,
    /// Publish lot genealogy, affected scope and incoming quality reads.
    #[arg(long = "world-lot-genealogy", requires = "db")]
    lot_genealogy: bool,
    /// Publish SPC charts, process capability and same-basis comparison reads.
    #[arg(long = "world-quality-spc", requires = "db")]
    quality_spc: bool,
    /// Publish window energy, peak load and good-piece intensity reads.
    #[arg(long = "world-energy-efficiency", requires = "db")]
    energy_efficiency: bool,
}

impl From<DesktopArgs> for mom_mcp::mes_world::DesktopDomains {
    fn from(value: DesktopArgs) -> Self {
        Self {
            equipment: value.equipment,
            quality: value.quality,
            warehouse: value.warehouse,
            planning: value.planning,
            lean: value.lean,
            lean_value_stream: value.lean_value_stream,
            shift_attainment: value.shift_attainment,
            equipment_losses: value.equipment_losses,
            quality_yield: value.quality_yield,
            inventory_operations: value.inventory_operations,
            quality_measurements: value.quality_measurements,
            process_series: value.process_series,
            lot_genealogy: value.lot_genealogy,
            quality_spc: value.quality_spc,
            energy_efficiency: value.energy_efficiency,
        }
    }
}

#[derive(Subcommand)]
enum Mode {
    /// Start the MCP probe on stdin and stdout.
    Stdio {
        #[arg(long)]
        db: PathBuf,
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=60_000))]
        response_delay_ms: u64,
        /// Expose scenario tools against an isolated test database.
        #[arg(long)]
        scenario_tools: bool,
        /// Serve observations for a host-managed Mock MES world.
        #[arg(long, conflicts_with_all = ["scenario_tools", "world_execute"])]
        world_read_only: bool,
        /// Bind this opt-in read channel to one run at the configured production site.
        #[arg(long, requires_all = ["world_read_only", "production_site"])]
        world_read_run: Option<String>,
        /// Serve the host's private Mock MES execution channel.
        #[arg(long, conflicts_with = "scenario_tools")]
        world_execute: bool,
        /// Enable quality management reads on the trusted production execution channel.
        #[arg(long, requires_all = ["world_execute", "production_site"])]
        world_quality_analysis: bool,
        /// Serve the World Protocol (read-only): `world.describe`, `world.observe`, `world.subscribe`.
        #[arg(
            long,
            conflicts_with_all = ["scenario_tools", "world_read_only", "world_execute", "control_tools", "world_read_run"],
            requires = "world_run"
        )]
        world_protocol: bool,
        /// The one run this World Protocol connection is bound to.
        #[arg(long, requires = "world_protocol")]
        world_run: Option<String>,
        /// Publish only the approved production archive for the bound run.
        #[arg(long = world_catalog::switches::ARCHIVE_READS, requires_all = ["world_protocol", "production_site"],
            conflicts_with = "world_equipment_list")]
        world_archive_reads: bool,
        /// Publish the approved equipment list for a site-bound World Protocol run.
        #[arg(long = world_catalog::switches::EQUIPMENT_LIST, requires_all = ["world_protocol", "production_site"])]
        world_equipment_list: bool,
        #[arg(
            long,
            requires = "scenario_tools",
            conflicts_with_all = ["world_read_only", "world_execute"]
        )]
        control_tools: bool,
        #[command(flatten)]
        production: production_settings::ProductionArgs,
    },
    /// Serve the deployment's single authorized business-domain binding.
    WorldAdapter {
        #[arg(long)]
        binding: PathBuf,
        #[command(flatten)]
        http: mom_mcp::streamable_http::Options,
    },
    /// Check the mapping of a database binding and print what a person has to confirm.
    DatabaseCheck {
        #[arg(long)]
        binding: PathBuf,
    },
    /// Serve one production run as a read-only MES world over stdio or Streamable HTTP.
    MesWorld {
        /// Database containing the run.
        #[arg(long, requires = "production_site")]
        db: PathBuf,
        /// Run authorized for this connection.
        #[arg(long)]
        world_run: String,
        #[command(flatten)]
        production: production_settings::ProductionArgs,
        #[command(flatten)]
        desktops: DesktopArgs,
        #[command(flatten)]
        http: mom_mcp::streamable_http::Options,
    },
    /// Serve a read-only Odoo World Protocol world on stdin and stdout.
    OdooWorldStdio {
        /// Odoo origin (HTTPS, or HTTP on a loopback address).
        #[arg(long)]
        url: String,
        /// Odoo database selected by the deployment host.
        #[arg(long)]
        database: String,
        /// Odoo company to which this process is bound.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=i64::MAX as u64))]
        company_id: u64,
        /// Optional business domain declared on the world card (`mes` or `erp`).
        #[arg(long, value_enum)]
        world_domain: Option<WorldDomainArg>,
        /// Environment variable that holds the Odoo bearer token.
        #[arg(long, default_value = "MOM_ODOO_TOKEN")]
        token_env: String,
    },
    /// Serve the settings endpoint for a host-selected site.
    SettingsStdio {
        #[arg(long)]
        site: settings::Site,
        #[arg(long)]
        draft_tools: bool,
        /// Open this site settings database.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Enable activation and restore with this host-selected operator.
        #[arg(long, requires = "db")]
        activation_actor: Option<String>,
        /// Enable read access to settings change records.
        #[arg(long, requires = "db")]
        audit_tools: bool,
    },
    /// Register a scenario definition from a trusted local caller.
    RegisterScenario {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        file: PathBuf,
    },
    /// Compare frozen run time against a candidate rule release without editing the database.
    AuditRunTime(production_settings::AuditArgs),
    /// Print the admin catalog of enableable World Protocol capabilities.
    WorldCatalog {
        /// Emit the static catalog as JSON on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Advance and commit one checkpoint in an isolated offline Mock MES database.
    OfflinePreheat(scenario::offline_preheat::Args),
    /// Reopen a completed offline checkpoint for trusted minute continuation.
    OfflinePreheatContinue(scenario::offline_preheat::ContinueArgs),
    /// Read archived offline events by cumulative cursor.
    OfflinePreheatHistory(scenario::offline_preheat::HistoryArgs),
    /// Serve the local operations workbench and browser acceptance environment.
    Web {
        #[arg(long)]
        db: PathBuf,
        #[arg(long, default_value_t = 4173)]
        port: u16,
        #[arg(long)]
        control_tools: bool,
        #[arg(long)]
        settings_site: Option<settings::Site>,
        #[arg(long, requires = "settings_site")]
        settings_drafts: bool,
        /// Open site settings separately from the acceptance database.
        #[arg(long, requires = "settings_site")]
        settings_db: Option<PathBuf>,
        #[arg(long, requires = "settings_db")]
        settings_activation_actor: Option<String>,
        #[arg(long, requires = "settings_db")]
        settings_audit: bool,
        /// Keep the original acceptance homepage and skip starting the workbench.
        #[arg(long, conflicts_with_all = ["preheat_dir", "preheat_worker"])]
        acceptance_only: bool,
        /// Store isolated preheat jobs. Defaults to the database path plus ".preheat".
        #[arg(long)]
        preheat_dir: Option<PathBuf>,
        /// Trusted preheat script, relative to the working directory. Requires Python 3.
        #[arg(long, default_value = "scripts/run_workbench_preheat.py")]
        preheat_worker: PathBuf,
        #[command(flatten)]
        production: production_settings::ProductionArgs,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().mode {
        Mode::Stdio {
            db,
            response_delay_ms,
            scenario_tools,
            world_read_only,
            world_read_run,
            world_execute,
            world_quality_analysis,
            world_protocol,
            world_run,
            world_archive_reads,
            world_equipment_list,
            control_tools,
            production,
        } => {
            let production = production.source();
            if world_protocol {
                let run = world_run.expect("clap requires --world-run with --world-protocol");
                if world_archive_reads {
                    let site = production
                        .expect("archive reads require a site")
                        .site
                        .id()
                        .to_owned();
                    return archive_world::ArchiveWorld::bind(db, site, run)?
                        .serve(rmcp::transport::stdio())
                        .await?
                        .waiting()
                        .await
                        .map(|_| ())
                        .map_err(Into::into);
                }
                return probe::Probe::world(db, production, run, world_equipment_list, None)?
                    .serve(rmcp::transport::stdio())
                    .await?
                    .waiting()
                    .await
                    .map(|_| ())
                    .map_err(Into::into);
            }
            use catalog::ScenarioAccess;
            let access = if world_read_only {
                Some(ScenarioAccess::ReadOnly)
            } else if world_execute {
                Some(ScenarioAccess::Execute)
            } else {
                scenario_tools.then_some(ScenarioAccess::Test {
                    control: control_tools,
                })
            };
            anyhow::ensure!(
                access.is_some() || production.is_none(),
                "production settings require a scenario endpoint"
            );
            probe::Probe::new(
                db,
                response_delay_ms,
                access,
                production,
                world_read_run,
                world_quality_analysis,
            )?
            .serve(rmcp::transport::stdio())
            .await?
            .waiting()
            .await?;
        }
        Mode::DatabaseCheck { binding } => {
            if !world_adapter::check_database(binding)? {
                std::process::exit(1);
            }
        }
        Mode::WorldAdapter { binding, http } => world_adapter::serve(binding, http).await?,
        Mode::MesWorld {
            db,
            world_run,
            production,
            desktops,
            http,
        } => {
            let service = probe::Probe::world(
                db,
                production.source(),
                world_run,
                true,
                Some(desktops.into()),
            )?;
            if let Some(listen) = http.http_listen {
                return mom_mcp::streamable_http::serve(service, listen, http).await;
            }
            service
                .serve(rmcp::transport::stdio())
                .await?
                .waiting()
                .await?;
        }
        Mode::OdooWorldStdio {
            url,
            database,
            company_id,
            world_domain,
            token_env,
        } => {
            if token_env.trim().is_empty() {
                anyhow::bail!("Odoo world requires a non-empty --token-env name");
            }
            let token = std::env::var(&token_env).map_err(|_| {
                anyhow::anyhow!("Odoo world requires the {token_env} environment variable")
            })?;
            let reader = mom_external_adapter::external_http::OdooWorldReader::new(
                &url, database, token, company_id,
            )
            .map_err(|error| anyhow::anyhow!("Cannot start the Odoo world: {error:?}"))?;
            odoo_world::OdooWorld {
                reader,
                domain: world_domain.map(WorldDomainArg::into),
            }
            .serve(rmcp::transport::stdio())
            .await?
            .waiting()
            .await?;
        }
        Mode::SettingsStdio {
            site,
            draft_tools,
            db,
            activation_actor,
            audit_tools,
        } => {
            settings::Settings::new(
                site,
                draft_tools,
                db.as_deref(),
                activation_actor,
                audit_tools,
            )?
            .serve(rmcp::transport::stdio())
            .await?
            .waiting()
            .await?;
        }
        Mode::RegisterScenario { db, file } => {
            scenario::Scenarios::new(db, None)?.register(&file)?
        }
        Mode::AuditRunTime(args) => println!("{}", production_settings::audit(args)?),
        Mode::WorldCatalog { json } => {
            anyhow::ensure!(json, "world-catalog requires --json");
            world_catalog::print_json();
        }
        Mode::OfflinePreheat(args) => println!("{}", scenario::offline_preheat::advance(args)?),
        Mode::OfflinePreheatContinue(args) => {
            println!("{}", scenario::offline_preheat::continue_run(args)?)
        }
        Mode::OfflinePreheatHistory(args) => {
            println!("{}", scenario::offline_preheat::history(args)?)
        }
        Mode::Web {
            db,
            port,
            control_tools,
            settings_site,
            settings_drafts,
            settings_db,
            settings_activation_actor,
            settings_audit,
            acceptance_only,
            preheat_dir,
            preheat_worker,
            production,
        } => {
            let settings = settings_site
                .map(|site| {
                    settings::Settings::new(
                        site,
                        settings_drafts,
                        settings_db.as_deref(),
                        settings_activation_actor,
                        settings_audit,
                    )
                })
                .transpose()?;
            let workbench = (!acceptance_only)
                .then(|| {
                    let dir = preheat_dir.unwrap_or_else(|| {
                        let mut name = db.as_os_str().to_os_string();
                        name.push(".preheat");
                        PathBuf::from(name)
                    });
                    web::preheat::Workbench::open(dir, preheat_worker)
                })
                .transpose()?;
            web::serve(
                db,
                port,
                control_tools,
                settings,
                production.source(),
                workbench,
            )
            .await?;
        }
    }
    Ok(())
}
