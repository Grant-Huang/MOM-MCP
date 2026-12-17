//! Legacy snapshot launcher for existing stdio and HTTP deployments.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    mom_mcp::analysis_snapshot::run_cli().await
}
