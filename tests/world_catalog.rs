//! Supplemental CLI checks for the admin world-catalog command.
//! Acceptance P25-50 runs the same assertions via `tests/stdio.rs`.

use std::process::Command;

use serde_json::{Value, json};

fn mom_mcp() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
}

#[test]
fn world_catalog_cli_matches_stdio_acceptance_surface() {
    let output = mom_mcp()
        .args(["world-catalog", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let catalog: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(catalog["ok"], true);
    assert_eq!(catalog["reason_code"], "not_enabled");
    assert!(
        catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "mes.production.read_archive_trend"
                && row["separate_connection"] == true
                && row["conflicts_with_flags"]
                    == json!(["--world-analysis-reads", "--world-equipment-list"]))
    );
}
