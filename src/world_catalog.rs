//! Admin-facing static catalog of enableable World Protocol capabilities.
//!
//! Independent of `world.describe`. Contains metadata only: no secrets, paths, or business data.
//! Startup switch names are the single source of truth for this catalog and for clap long flags
//! in `main` (verified by tests).

use serde_json::{Value, json};

use crate::{
    archive_world, energy_efficiency, equipment_losses, inventory_operations, lean_value_stream,
    lot_genealogy, planning_facts, process_series, quality_measurements, quality_spc,
    quality_yield, shift_attainment, shift_capacity, world_analysis,
};

pub(crate) const CATALOG_VERSION: &str = "1";
pub(crate) const REASON_NOT_ENABLED: &str = "not_enabled";
pub(crate) const MATURITY_PROTOTYPE: &str = "prototype";

/// Clap long names shared with `mom-mcp stdio` / `analysis_snapshot`.
pub(crate) mod switches {
    pub const EQUIPMENT_LIST: &str = "world-equipment-list";
    pub const ARCHIVE_READS: &str = "world-archive-reads";
    pub const SHIFT_ATTAINMENT: &str = "world-shift-attainment";
    /// Accepted only by `analysis_snapshot`; rejected by `mom-mcp stdio`.
    pub const WORLD_CARD_V1_2: &str = "world-card-v1-2";
    pub const LEAN_VALUE_STREAM: &str = "world-lean-value-stream";
    pub const EQUIPMENT_LOSSES: &str = "world-equipment-losses";
    pub const QUALITY_YIELD: &str = "world-quality-yield";
    pub const INVENTORY_OPERATIONS: &str = "world-inventory-operations";
    pub const QUALITY_MEASUREMENTS: &str = "world-quality-measurements";
    pub const PROCESS_SERIES: &str = "world-process-series";
    pub const LOT_GENEALOGY: &str = "world-lot-genealogy";
    pub const QUALITY_SPC: &str = "world-quality-spc";
    pub const ENERGY_EFFICIENCY: &str = "world-energy-efficiency";

    pub const STDIO_ENABLE: &[&str] = &[EQUIPMENT_LIST, ARCHIVE_READS];
}

pub(crate) mod requires {
    pub const SITE_BINDING: &str = "production_site_binding";
    pub const SHIFT_CAPACITY_PLAN: &str = "analysis_plan.shift_capacity";
    pub const PLANNING_INTERVENTIONS: &str = "planning_interventions";
    pub const APPROVED_ARCHIVE: &str = "approved_offline_archive";
    pub const ANALYSIS_SNAPSHOT: &str = "analysis_snapshot_launcher";
}

pub(crate) mod launchers {
    pub const STDIO: &str = "mom-mcp stdio";
    pub const ANALYSIS_SNAPSHOT: &str = "analysis_snapshot";
    pub const MES_WORLD: &str = "mom-mcp mes-world";
}

fn flag(long: &str) -> String {
    format!("--{long}")
}

#[derive(Clone, Copy)]
struct Switch {
    long: &'static str,
    /// Other enable switches that cannot share one process.
    conflicts: &'static [&'static str],
    /// Archive (and similar) must use a dedicated connection.
    separate_connection: bool,
    accepted_by: &'static str,
}

/// Canonical enable-switch table. New opt-in world switches must be added here.
const SWITCHES: &[Switch] = &[
    Switch {
        long: switches::EQUIPMENT_LIST,
        conflicts: &[switches::ARCHIVE_READS],
        separate_connection: false,
        accepted_by: launchers::STDIO,
    },
    Switch {
        long: switches::ARCHIVE_READS,
        conflicts: &[switches::EQUIPMENT_LIST],
        separate_connection: true,
        accepted_by: launchers::STDIO,
    },
    Switch {
        long: switches::WORLD_CARD_V1_2,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::ANALYSIS_SNAPSHOT,
    },
    Switch {
        long: switches::LEAN_VALUE_STREAM,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::SHIFT_ATTAINMENT,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::EQUIPMENT_LOSSES,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::QUALITY_YIELD,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::INVENTORY_OPERATIONS,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::QUALITY_MEASUREMENTS,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::PROCESS_SERIES,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::LOT_GENEALOGY,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::QUALITY_SPC,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
    Switch {
        long: switches::ENERGY_EFFICIENCY,
        conflicts: &[],
        separate_connection: false,
        accepted_by: launchers::MES_WORLD,
    },
];

fn switch(long: &str) -> &'static Switch {
    SWITCHES
        .iter()
        .find(|row| row.long == long)
        .expect("catalog switch must be registered in SWITCHES")
}

#[derive(Clone, Copy)]
struct Entry {
    id: &'static str,
    label: &'static str,
    kind: &'static str,
    enable: Option<&'static str>,
    requires: &'static [&'static str],
}

const PLANNING_EVENTS_LABEL: &str = "续读计划干预事件";

/// Canonical enableable operations. New publishable ops must extend this list.
const ENTRIES: &[Entry] = &[
    Entry {
        id: world_analysis::FIND,
        label: world_analysis::FIND_LABEL,
        kind: "query",
        enable: None,
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: world_analysis::DELAY,
        label: world_analysis::DELAY_LABEL,
        kind: "query",
        enable: None,
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: world_analysis::ORDER,
        label: world_analysis::ORDER_LABEL,
        kind: "query",
        enable: None,
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: world_analysis::STANDARD,
        label: world_analysis::STANDARD_LABEL,
        kind: "query",
        enable: None,
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: world_analysis::CALENDAR,
        label: world_analysis::CALENDAR_LABEL,
        kind: "query",
        enable: None,
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: shift_capacity::OPERATION,
        label: world_analysis::SHIFT_CAPACITY_LABEL,
        kind: "query",
        enable: None,
        requires: &[requires::SITE_BINDING, requires::SHIFT_CAPACITY_PLAN],
    },
    Entry {
        id: lean_value_stream::OPERATION,
        label: lean_value_stream::LABEL,
        kind: "query",
        enable: Some(switches::LEAN_VALUE_STREAM),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: shift_attainment::OPERATION,
        label: shift_attainment::LABEL,
        kind: "query",
        enable: Some(switches::SHIFT_ATTAINMENT),
        requires: &[requires::SITE_BINDING, requires::SHIFT_CAPACITY_PLAN],
    },
    Entry {
        id: shift_attainment::LIST,
        label: mom_mcp::mes_world::SHIFT_PLANS_LABEL,
        kind: "query",
        enable: Some(switches::SHIFT_ATTAINMENT),
        requires: &[requires::SITE_BINDING, requires::SHIFT_CAPACITY_PLAN],
    },
    Entry {
        id: equipment_losses::OPERATION,
        label: equipment_losses::LABEL,
        kind: "query",
        enable: Some(switches::EQUIPMENT_LOSSES),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: quality_yield::OPERATION,
        label: quality_yield::LABEL,
        kind: "query",
        enable: Some(switches::QUALITY_YIELD),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: inventory_operations::OPERATION,
        label: inventory_operations::LABEL,
        kind: "query",
        enable: Some(switches::INVENTORY_OPERATIONS),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: quality_measurements::OPERATION,
        label: quality_measurements::LABEL,
        kind: "query",
        enable: Some(switches::QUALITY_MEASUREMENTS),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: process_series::OPERATION,
        label: process_series::LABEL,
        kind: "query",
        enable: Some(switches::PROCESS_SERIES),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: lot_genealogy::OPERATION,
        label: lot_genealogy::LABEL,
        kind: "query",
        enable: Some(switches::LOT_GENEALOGY),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: quality_spc::OPERATION,
        label: quality_spc::LABEL,
        kind: "query",
        enable: Some(switches::QUALITY_SPC),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: energy_efficiency::OPERATION,
        label: energy_efficiency::LABEL,
        kind: "query",
        enable: Some(switches::ENERGY_EFFICIENCY),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: "mes.events.subscribe_planning",
        label: PLANNING_EVENTS_LABEL,
        kind: "subscribe",
        enable: None,
        requires: &[requires::SITE_BINDING, requires::PLANNING_INTERVENTIONS],
    },
    Entry {
        id: world_analysis::EQUIPMENT,
        label: world_analysis::EQUIPMENT_LABEL,
        kind: "query",
        enable: Some(switches::EQUIPMENT_LIST),
        requires: &[requires::SITE_BINDING],
    },
    Entry {
        id: archive_world::OBSERVE_ARCHIVE,
        label: archive_world::OBSERVE_ARCHIVE_LABEL,
        kind: "observe",
        enable: Some(switches::ARCHIVE_READS),
        requires: &[requires::SITE_BINDING, requires::APPROVED_ARCHIVE],
    },
    Entry {
        id: archive_world::QUERY,
        label: archive_world::QUERY_LABEL,
        kind: "query",
        enable: Some(switches::ARCHIVE_READS),
        requires: &[requires::SITE_BINDING, requires::APPROVED_ARCHIVE],
    },
    Entry {
        id: world_analysis::FIND,
        label: world_analysis::FIND_LABEL,
        kind: "query",
        enable: Some(switches::WORLD_CARD_V1_2),
        requires: &[requires::ANALYSIS_SNAPSHOT],
    },
    Entry {
        id: world_analysis::DELAY,
        label: world_analysis::DELAY_LABEL,
        kind: "query",
        enable: Some(switches::WORLD_CARD_V1_2),
        requires: &[requires::ANALYSIS_SNAPSHOT],
    },
];

fn entry_json(entry: &Entry) -> Value {
    let sw = entry.enable.map(switch);
    let mut row = json!({
        "id": entry.id,
        "label": entry.label,
        "kind": entry.kind,
        "maturity": MATURITY_PROTOTYPE,
        "reason_code": REASON_NOT_ENABLED,
        "enable_flags": entry.enable.into_iter().map(flag).collect::<Vec<_>>(),
        "requires": entry.requires,
        "conflicts_with_flags": sw.into_iter().flat_map(|sw| sw.conflicts).map(|name| flag(name)).collect::<Vec<_>>(),
        "separate_connection": sw.is_some_and(|sw| sw.separate_connection),
        "accepted_by": sw.map_or(launchers::MES_WORLD, |sw| sw.accepted_by),
    });
    if entry.id == "mes.events.subscribe_planning" {
        row["event_kinds"] = json!(planning_facts::EVENTS);
    }
    if entry.id == shift_capacity::OPERATION {
        row["produces"] = json!(shift_capacity::CONTRACT);
    }
    if entry.id == lean_value_stream::OPERATION {
        row["produces"] = json!(lean_value_stream::CONTRACT);
    }
    if entry.id == shift_attainment::OPERATION {
        row["produces"] = json!(shift_attainment::CONTRACT);
    }
    if entry.id == shift_attainment::LIST {
        row["produces"] = json!(mom_mcp::mes_world::SHIFT_PLANS_CONTRACT);
    }
    if entry.id == equipment_losses::OPERATION {
        row["produces"] = json!(equipment_losses::CONTRACT);
    }
    if entry.id == quality_yield::OPERATION {
        row["produces"] = json!(quality_yield::CONTRACT);
    }
    if entry.id == inventory_operations::OPERATION {
        row["produces"] = json!(inventory_operations::CONTRACT);
    }
    if entry.id == quality_measurements::OPERATION {
        row["produces"] = json!(quality_measurements::CONTRACT);
    }
    if entry.id == process_series::OPERATION {
        row["produces"] = json!(process_series::CONTRACT);
    }
    if entry.id == lot_genealogy::OPERATION {
        row["produces"] = json!(lot_genealogy::CONTRACT);
    }
    if entry.id == quality_spc::OPERATION {
        row["produces"] = json!(quality_spc::CONTRACT);
    }
    if entry.id == energy_efficiency::OPERATION {
        row["produces"] = json!(energy_efficiency::CONTRACT);
    }
    row
}

/// Static admin catalog. Metadata only.
pub(crate) fn catalog() -> Value {
    json!({
        "ok": true,
        "catalog_version": CATALOG_VERSION,
        "reason_code": REASON_NOT_ENABLED,
        "stdio_enable_flags": switches::STDIO_ENABLE.iter().map(|name| flag(name)).collect::<Vec<_>>(),
        "entries": ENTRIES.iter().map(entry_json).collect::<Vec<_>>(),
    })
}

pub(crate) fn print_json() {
    println!("{}", catalog());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn catalog_is_metadata_only() {
        let text = catalog().to_string();
        for leak in [
            "sqlite", "token", "MOM_ODOO", "/srv/", "password", "secret", "fixture",
        ] {
            assert!(
                !text
                    .to_ascii_lowercase()
                    .contains(&leak.to_ascii_lowercase()),
                "catalog must not mention {leak}"
            );
        }
        assert!(text.contains(REASON_NOT_ENABLED));
    }

    #[test]
    fn site_binding_is_required_for_stdio_enable_ops() {
        for entry in ENTRIES {
            let sw = entry.enable.map(switch);
            if sw.is_none_or(|sw| sw.accepted_by == launchers::STDIO) {
                assert!(
                    entry.requires.contains(&requires::SITE_BINDING),
                    "{} must require site binding",
                    entry.id
                );
            }
        }
    }

    #[test]
    fn archive_mutex_against_equipment() {
        let archive = switch(switches::ARCHIVE_READS);
        assert_eq!(archive.conflicts, &[switches::EQUIPMENT_LIST]);
        assert!(archive.separate_connection);
        let expected = [flag(switches::EQUIPMENT_LIST)];
        for entry in ENTRIES
            .iter()
            .filter(|e| e.enable == Some(switches::ARCHIVE_READS))
        {
            let row = entry_json(entry);
            assert_eq!(row["separate_connection"], true);
            let conflicts: BTreeSet<_> = row["conflicts_with_flags"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(conflicts, expected.iter().cloned().collect::<BTreeSet<_>>());
        }
        assert!(
            switch(switches::EQUIPMENT_LIST)
                .conflicts
                .contains(&switches::ARCHIVE_READS)
        );
    }

    #[test]
    fn shift_capacity_requires_registered_plan() {
        let entry = ENTRIES
            .iter()
            .find(|e| e.id == shift_capacity::OPERATION)
            .unwrap();
        assert!(entry.requires.contains(&requires::SHIFT_CAPACITY_PLAN));
    }

    #[test]
    fn world_card_v1_2_is_analysis_snapshot_only() {
        let sw = switch(switches::WORLD_CARD_V1_2);
        assert_eq!(sw.accepted_by, launchers::ANALYSIS_SNAPSHOT);
        assert!(!switches::STDIO_ENABLE.contains(&switches::WORLD_CARD_V1_2));
    }

    #[test]
    fn every_switch_has_at_least_one_entry() {
        for sw in SWITCHES {
            assert!(
                ENTRIES.iter().any(|e| e.enable == Some(sw.long)),
                "switch --{} has no catalog entry",
                sw.long
            );
        }
    }

    #[test]
    fn analysis_card_ops_are_covered_by_catalog() {
        let mut capabilities = json!({});
        world_analysis::extend_card(
            &mut capabilities,
            "SITE-A",
            world_analysis::Access {
                analysis: true,
                equipment: true,
                shift_capacity: true,
                planning_events: true,
                lean_value_stream: true,
                shift_attainment: true,
                equipment_losses: true,
                quality_yield: true,
                inventory_operations: true,
                quality_measurements: true,
                process_series: true,
                lot_genealogy: true,
                quality_spc: true,
                energy_efficiency: true,
            },
        );
        let published: BTreeSet<_> = capabilities["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|op| matches!(op["kind"].as_str(), Some("query")))
            .map(|op| op["id"].as_str().unwrap())
            .collect();
        let cataloged: BTreeSet<_> = ENTRIES
            .iter()
            .filter(|e| e.kind == "query" && e.enable != Some(switches::WORLD_CARD_V1_2))
            .map(|e| e.id)
            .collect();
        assert!(
            published.is_subset(&cataloged),
            "card ops missing from catalog: {:?}",
            published.difference(&cataloged).collect::<Vec<_>>()
        );
        for kind in planning_facts::EVENTS {
            assert!(catalog()["entries"].as_array().unwrap().iter().any(|e| {
                e["event_kinds"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|v| v == kind))
            }));
        }
    }

    #[test]
    fn archive_card_ops_are_covered_by_catalog() {
        for id in [archive_world::OBSERVE_ARCHIVE, archive_world::QUERY] {
            assert!(
                ENTRIES
                    .iter()
                    .any(|e| e.id == id && e.enable == Some(switches::ARCHIVE_READS))
            );
        }
    }
}
