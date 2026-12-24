//! Shared minute projection for online advance and offline preheat.
//!
//! Timeline remains the only clock. This module only writes business
//! projections after DES has already produced the minute's events.

use rusqlite::Transaction;

use super::Definition;
use crate::{production_settings::RunSettings, simulation::Simulation};

/// Frozen cross-domain order. Later stages may read facts written earlier
/// in the same minute. Arrival deposits land before timed material issue.
/// Process sampling follows timed operations so the minute's equipment
/// activity and fault state are already recorded.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const ORDER: [&str; 8] = [
    "warehouse_events",
    "order_arrivals",
    "material_receipts",
    "equipment_events",
    "timed_operations",
    "process_sampling",
    "assembly_receipt",
    "warehouse_finish",
];

pub(super) struct Projection<'a> {
    pub definition: &'a mut Definition,
    pub settings: Option<&'a RunSettings>,
    pub run: &'a str,
    pub committed_events: usize,
    pub clock: u64,
    pub receipt_inspection: Option<bool>,
    pub timed_minute: Option<i64>,
    /// Online minute workflow scans the retained timeline. Offline preheat
    /// scans only the events produced by this commit.
    pub scan_retained_timeline: bool,
    pub project_equipment: bool,
    pub run_timed_operations: bool,
}

pub(super) fn project(
    tx: &Transaction<'_>,
    input: Projection<'_>,
    state: &mut Simulation,
) -> anyhow::Result<Result<(), &'static str>> {
    let Projection {
        definition,
        settings,
        run,
        committed_events,
        clock,
        receipt_inspection,
        timed_minute,
        scan_retained_timeline,
        project_equipment,
        run_timed_operations,
    } = input;
    let _ = ORDER;
    if definition.warehouse_plan.is_some() {
        crate::warehouse::begin_postings(tx, run, clock)?;
        crate::warehouse::project_events(
            tx,
            run,
            &state.timeline.events[committed_events..],
            clock,
            receipt_inspection,
        )?;
    }
    if let Some(template) = definition.order_arrival_template.clone() {
        super::project_order_arrivals(
            tx,
            run,
            &template,
            &mut definition.work_orders,
            &state.timeline.events[committed_events..],
        )?;
        definition.register_arrival_dues(&state.timeline.events[committed_events..]);
    }
    let manufacturing = definition.manufacturing.is_some();
    let auto_start = definition
        .manufacturing
        .as_ref()
        .is_some_and(|setup| setup.auto_start_arrivals);
    if manufacturing {
        let setup = definition
            .manufacturing
            .as_ref()
            .expect("manufacturing setup");
        let scanned = if scan_retained_timeline {
            state.timeline.events.as_slice()
        } else {
            &state.timeline.events[committed_events..]
        };
        crate::mes::project_receipts(tx, run, setup, &definition.work_orders, scanned)?;
        if project_equipment {
            crate::mes::project_equipment(tx, run, setup, &definition.work_orders, scanned)?;
        }
    }
    if manufacturing
        && run_timed_operations
        && auto_start
        && let Some(minute) = timed_minute
        && let Err(code) = definition.project_timed_operations(tx, run, settings, minute, state)?
    {
        return Ok(Err(code));
    }
    if let Some(config) = &definition.process_sampling {
        let activity = sampling_activity(state);
        crate::process_sampling::project(tx, run, config, clock, activity.as_ref())?;
    }
    if let Some(setup) = &definition.assembly {
        crate::assembly::project_receipt(tx, run, setup, &state.timeline.events)?;
    }
    if definition.warehouse_plan.is_some() {
        crate::warehouse::finish_postings(tx, run)?;
        if let Some(config) = definition.warehouse_plan.as_ref() {
            let site = settings.map(RunSettings::site).unwrap_or("");
            crate::warehouse::confirm_due_counts(
                tx,
                run,
                site,
                config,
                definition.manufacturing.as_ref(),
                clock,
                &state.timeline.events,
            )?;
        }
    }
    Ok(Ok(()))
}

fn sampling_activity(
    state: &Simulation,
) -> Option<std::collections::BTreeMap<String, &'static str>> {
    let monitor = state.equipment.as_ref()?;
    let mut activity = std::collections::BTreeMap::new();
    for asset in monitor.config.devices.keys() {
        if let Some(current) = monitor.recorded_activity(asset) {
            activity.insert(asset.clone(), current.load_label());
        }
    }
    Some(activity)
}

#[cfg(test)]
mod tests {
    use super::ORDER;

    #[test]
    fn projection_order_keeps_arrivals_before_timed_issue() {
        assert_eq!(
            ORDER,
            [
                "warehouse_events",
                "order_arrivals",
                "material_receipts",
                "equipment_events",
                "timed_operations",
                "process_sampling",
                "assembly_receipt",
                "warehouse_finish",
            ]
        );
        let arrivals = ORDER
            .iter()
            .position(|stage| *stage == "order_arrivals")
            .unwrap();
        let timed = ORDER
            .iter()
            .position(|stage| *stage == "timed_operations")
            .unwrap();
        let receipts = ORDER
            .iter()
            .position(|stage| *stage == "material_receipts")
            .unwrap();
        assert!(arrivals < receipts && receipts < timed);
    }
}
