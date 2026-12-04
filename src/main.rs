mod assembly;
mod bom;
mod catalog;
mod fabrication;
mod finished_output;
mod genealogy;
mod inventory;
mod items;
mod lot_quality;
mod mes;
mod operation_reversals;
mod operations;
mod probe;
mod production_settings;
mod quality;
mod receipt_reversals;
mod reconciliation;
mod reservations;
mod routes;
mod scenario;
mod settings;
mod settings_drafts;
mod settings_structure;
mod settings_versions;
mod simulation;
mod smt;
mod snapshots;
mod transfers;
mod web;
mod wip;

use clap::{Parser, Subcommand};
use rmcp::ServiceExt;
use std::path::PathBuf;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Start the MCP probe on stdin and stdout.
    Stdio {
        #[arg(long)]
        db: PathBuf,
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=60_000))]
        response_delay_ms: u64,
        #[arg(long)]
        scenario_tools: bool,
        #[arg(long, requires = "scenario_tools")]
        control_tools: bool,
        #[command(flatten)]
        production: production_settings::ProductionArgs,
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
    /// Serve the loopback-only browser acceptance environment.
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
            control_tools,
            production,
        } => {
            let production = production.source();
            anyhow::ensure!(
                scenario_tools || production.is_none(),
                "production settings require scenario tools"
            );
            probe::Probe::new(
                db,
                response_delay_ms,
                scenario_tools,
                control_tools,
                production,
            )?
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
        Mode::Web {
            db,
            port,
            control_tools,
            settings_site,
            settings_drafts,
            settings_db,
            settings_activation_actor,
            settings_audit,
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
            web::serve(db, port, control_tools, settings, production.source()).await?;
        }
    }
    Ok(())
}
