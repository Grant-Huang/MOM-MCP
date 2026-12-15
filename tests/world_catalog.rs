//! Admin world-catalog CLI and describe non-regression for enableable capabilities.

use std::process::Command;

use serde_json::{Value, json};

fn mom_mcp() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
}

#[test]
fn world_catalog_json_lists_mutex_site_and_reason_codes() {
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
    assert_eq!(catalog["catalog_version"], "1");

    let entries = catalog["entries"].as_array().unwrap();
    assert!(!entries.is_empty());

    let archive = entries
        .iter()
        .find(|row| row["id"] == "mes.production.read_archive_trend")
        .unwrap();
    assert_eq!(archive["enable_flags"], json!(["--world-archive-reads"]));
    assert_eq!(archive["separate_connection"], true);
    assert!(
        archive["conflicts_with_flags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|flag| flag == "--world-analysis-reads")
    );
    assert!(
        archive["conflicts_with_flags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|flag| flag == "--world-equipment-list")
    );
    assert!(
        archive["requires"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "production_site_binding")
    );

    let capacity = entries
        .iter()
        .find(|row| row["id"] == "mes.production.read_shift_capacity_snapshot")
        .unwrap();
    assert!(
        capacity["requires"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "analysis_plan.shift_capacity")
    );

    for row in entries {
        assert_eq!(row["reason_code"], "not_enabled");
        assert_eq!(row["maturity"], "prototype");
        assert!(row.get("id").and_then(Value::as_str).is_some());
        assert!(row.get("label").and_then(Value::as_str).is_some());
        assert!(
            row["enable_flags"]
                .as_array()
                .unwrap()
                .iter()
                .all(|flag| { flag.as_str().unwrap().starts_with("--") })
        );
    }

    let text = String::from_utf8(output.stdout).unwrap();
    for leak in ["token", "MOM_ODOO", "/srv/", "password", "secret"] {
        assert!(
            !text
                .to_ascii_lowercase()
                .contains(&leak.to_ascii_lowercase()),
            "catalog leaked {leak}"
        );
    }
}

#[test]
fn world_card_v1_2_is_rejected_by_stdio() {
    let output = mom_mcp()
        .args(["stdio", "--db", "probe.sqlite3", "--world-card-v1-2"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--world-card-v1-2")
            || stderr.contains("unexpected argument")
            || stderr.contains("unexpected"),
        "{stderr}"
    );
}

#[test]
fn stdio_help_lists_every_catalog_stdio_switch() {
    let catalog: Value = serde_json::from_slice(
        &mom_mcp()
            .args(["world-catalog", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let help =
        String::from_utf8(mom_mcp().args(["stdio", "--help"]).output().unwrap().stdout).unwrap();
    for flag in catalog["stdio_enable_flags"].as_array().unwrap() {
        let name = flag.as_str().unwrap();
        assert!(
            help.contains(name),
            "stdio --help missing catalog switch {name}"
        );
    }
    assert!(!help.contains("--world-card-v1-2"));
}
