//! Trusted arrival, replenishment and indirect consumption facts scheduled on the DES clock.

use std::collections::BTreeMap;
use std::ops::Deref;

use anyhow::ensure;
use mom_des::{Candidate, Event, Intervention, Model};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{inventory, scenario::identifier};

pub(crate) const EVENT: &str = "warehouse_calendar_tick";
const DAY_MINUTES: u64 = 1_440;
// Bound the expanded plan, including separate adjustment and arrival records.
const MAX_FACTS: u64 = 10_000;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Calendar {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    receipts: BTreeMap<String, Receipt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    replenishments: BTreeMap<String, Replenishment>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    consumptions: BTreeMap<String, Consumption>,
}

/// Indirect material drawn by a cost center on fixed days, without a work order.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Consumption {
    item_id: String,
    quantity: String,
    unit: String,
    location: String,
    cost_center: String,
    first_day: u32,
    last_day: u32,
    #[serde(default = "daily")]
    every_days: u32,
    minute_of_day: u16,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    purchase: Option<Purchase>,
    item_id: String,
    quantity: String,
    unit: String,
    location: String,
    first_day: u32,
    last_day: u32,
    #[serde(default = "daily")]
    every_days: u32,
    minute_of_day: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    exceptions: BTreeMap<u32, Exception>,
}

/// A supplier commits the full quantity before either delivery. The second
/// delivery closes the order and carries any segregated nonconforming pieces.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Purchase {
    supplier: String,
    lead_minutes: u64,
    first_each: u32,
    balance_delay: u64,
    defective_each: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit_cost_minor: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Source {
    supplier: String,
    supplier_lot: String,
    nonconforming: bool,
}

const fn daily() -> u32 {
    1
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Exception {
    Cancel,
    Delay { delay_minutes: u64 },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Replenishment {
    item_id: String,
    lot_id: String,
    quantity: String,
    unit: String,
    from_location: String,
    to_location: String,
    day: u32,
    minute_of_day: u16,
}

#[derive(Default, Serialize)]
struct Tick {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    commitments: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    receipt_adjustments: Vec<Adjustment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    receipts: Vec<Arrival>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    replenishments: Vec<Transfer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    consumptions: Vec<Usage>,
}

#[derive(Serialize)]
struct Adjustment {
    #[serde(flatten)]
    receipt: Arrival,
    action: &'static str,
    revised_minute: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Arrival {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<Source>,
    pub(crate) schedule_id: String,
    pub(crate) item_id: String,
    pub(crate) lot_id: String,
    pub(crate) quantity: String,
    pub(crate) unit: String,
    pub(crate) location: String,
    pub(crate) planned_minute: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Transfer {
    pub(crate) transfer_id: String,
    pub(crate) item_id: String,
    pub(crate) lot_id: String,
    pub(crate) quantity: String,
    pub(crate) unit: String,
    pub(crate) from_location: String,
    pub(crate) to_location: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Usage {
    pub(crate) schedule_id: String,
    pub(crate) item_id: String,
    pub(crate) quantity: String,
    pub(crate) unit: String,
    pub(crate) location: String,
    pub(crate) cost_center: String,
}

impl Arrival {
    pub fn quarantine(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.nonconforming)
    }
}

fn minute(day: u32, minute_of_day: u16) -> u64 {
    u64::from(day) * DAY_MINUTES + u64::from(minute_of_day)
}

fn lot_id(schedule_id: &str, day: u32) -> String {
    format!("IN-{schedule_id}-D{day}")
}

fn validate_item(item_id: &str, unit: &str, quantity: &str) -> anyhow::Result<()> {
    ensure!(
        identifier(item_id) && identifier(unit),
        "invalid calendar item or unit"
    );
    ensure!(
        inventory::parse_quantity(quantity)
            .is_some_and(|amount| unit != "each" || amount % inventory::QUANTITY_SCALE == 0),
        "invalid calendar quantity for {item_id}"
    );
    Ok(())
}

impl Calendar {
    pub(crate) fn receipt_place(&self, schedule_id: &str) -> Option<(&str, &str, &str)> {
        self.receipts.get(schedule_id).map(|receipt| {
            (
                receipt.item_id.as_str(),
                receipt.unit.as_str(),
                receipt.location.as_str(),
            )
        })
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.receipts.is_empty()
                || !self.replenishments.is_empty()
                || !self.consumptions.is_empty(),
            "warehouse calendar requires at least one schedule"
        );
        let mut total = self.replenishments.len() as u64;
        for (id, receipt) in &self.receipts {
            validate_item(&receipt.item_id, &receipt.unit, &receipt.quantity)?;
            ensure!(
                identifier(id)
                    && identifier(&lot_id(id, receipt.last_day))
                    && identifier(&receipt.location)
                    && receipt.first_day <= receipt.last_day
                    && receipt.every_days > 0
                    && u64::from(receipt.minute_of_day) < DAY_MINUTES,
                "invalid receipt schedule {id}"
            );
            let count = u64::from((receipt.last_day - receipt.first_day) / receipt.every_days) + 1;
            total += count;
            if let Some(p) = &receipt.purchase {
                let pieces = inventory::parse_quantity(&receipt.quantity).unwrap()
                    / inventory::QUANTITY_SCALE;
                ensure!(
                    receipt.unit == "each"
                        && identifier(&p.supplier)
                        && identifier(&format!("{}-H", lot_id(id, receipt.last_day)))
                        && p.first_each > 0
                        && i64::from(p.first_each) + i64::from(p.defective_each) < pieces
                        && p.lead_minutes > 0
                        && p.lead_minutes < minute(receipt.first_day, receipt.minute_of_day)
                        && p.balance_delay > 0
                        && p.balance_delay
                            <= i64::MAX as u64 - minute(receipt.last_day, receipt.minute_of_day)
                        && receipt.exceptions.is_empty(),
                    "invalid split purchase {id}"
                );
                total += count * (2 + u64::from(p.defective_each > 0));
            }
            for (&day, exception) in &receipt.exceptions {
                ensure!(
                    day >= receipt.first_day
                        && day <= receipt.last_day
                        && (day - receipt.first_day).is_multiple_of(receipt.every_days),
                    "receipt exception day {day} is outside schedule {id}"
                );
                if let Exception::Delay { delay_minutes } = exception {
                    ensure!(
                        *delay_minutes > 0
                            && *delay_minutes
                                <= i64::MAX as u64 - minute(day, receipt.minute_of_day),
                        "invalid delay for receipt schedule {id} on day {day}"
                    );
                    total += 1;
                }
            }
        }
        for (id, usage) in &self.consumptions {
            validate_item(&usage.item_id, &usage.unit, &usage.quantity)?;
            ensure!(
                identifier(id)
                    && identifier(&usage.location)
                    && identifier(&usage.cost_center)
                    && usage.first_day <= usage.last_day
                    && usage.every_days > 0
                    && u64::from(usage.minute_of_day) < DAY_MINUTES,
                "invalid consumption schedule {id}"
            );
            total += u64::from((usage.last_day - usage.first_day) / usage.every_days) + 1;
        }
        ensure!(
            total <= MAX_FACTS,
            "warehouse calendar exceeds {MAX_FACTS} facts"
        );
        for (id, transfer) in &self.replenishments {
            validate_item(&transfer.item_id, &transfer.unit, &transfer.quantity)?;
            ensure!(
                identifier(id)
                    && identifier(&transfer.lot_id)
                    && identifier(&transfer.from_location)
                    && identifier(&transfer.to_location)
                    && transfer.from_location != transfer.to_location
                    && u64::from(transfer.minute_of_day) < DAY_MINUTES,
                "invalid replenishment {id}"
            );
        }
        Ok(())
    }

    fn candidates(&self) -> impl Iterator<Item = Candidate> {
        let mut ticks = BTreeMap::<u64, Tick>::new();
        for (id, receipt) in &self.receipts {
            for day in (receipt.first_day..=receipt.last_day).step_by(receipt.every_days as usize) {
                let planned = minute(day, receipt.minute_of_day);
                let arrival = Arrival {
                    source: None,
                    schedule_id: id.clone(),
                    item_id: receipt.item_id.clone(),
                    lot_id: lot_id(id, day),
                    quantity: receipt.quantity.clone(),
                    unit: receipt.unit.clone(),
                    location: receipt.location.clone(),
                    planned_minute: planned,
                };
                if let Some(p) = &receipt.purchase {
                    let balance = planned + p.balance_delay;
                    let pieces = inventory::parse_quantity(&arrival.quantity).unwrap()
                        / inventory::QUANTITY_SCALE;
                    ticks.entry(planned-p.lead_minutes).or_default().commitments.push(serde_json::json!({
                        "supplier":p.supplier,"supplier_lot":arrival.lot_id,"item_id":arrival.item_id,
                        "quantity":arrival.quantity,"unit":arrival.unit,"due_minute":planned,
                        "unit_cost_minor":p.unit_cost_minor
                    }));
                    let first = i64::from(p.first_each);
                    let held = i64::from(p.defective_each);
                    for (at, suffix, qty, nonconforming) in [
                        (planned, "", first, false),
                        (balance, "-B", pieces - first - held, false),
                        (balance, "-H", held, true),
                    ] {
                        if qty == 0 {
                            continue;
                        }
                        ticks.entry(at).or_default().receipts.push(Arrival {
                            source: Some(Source {
                                supplier: p.supplier.clone(),
                                supplier_lot: arrival.lot_id.clone(),
                                nonconforming,
                            }),
                            lot_id: format!("{}{suffix}", arrival.lot_id),
                            quantity: qty.to_string(),
                            ..arrival.clone()
                        });
                    }
                    continue;
                }
                let at =
                    match receipt.exceptions.get(&day) {
                        Some(Exception::Cancel) => {
                            ticks.entry(planned).or_default().receipt_adjustments.push(
                                Adjustment {
                                    receipt: arrival,
                                    action: "cancelled",
                                    revised_minute: None,
                                },
                            );
                            continue;
                        }
                        Some(Exception::Delay { delay_minutes }) => {
                            let revised = planned + *delay_minutes;
                            ticks.entry(planned).or_default().receipt_adjustments.push(
                                Adjustment {
                                    receipt: arrival.clone(),
                                    action: "delayed",
                                    revised_minute: Some(revised),
                                },
                            );
                            revised
                        }
                        None => planned,
                    };
                ticks.entry(at).or_default().receipts.push(arrival);
            }
        }
        for (id, transfer) in &self.replenishments {
            let at = minute(transfer.day, transfer.minute_of_day);
            ticks.entry(at).or_default().replenishments.push(Transfer {
                transfer_id: id.clone(),
                item_id: transfer.item_id.clone(),
                lot_id: transfer.lot_id.clone(),
                quantity: transfer.quantity.clone(),
                unit: transfer.unit.clone(),
                from_location: transfer.from_location.clone(),
                to_location: transfer.to_location.clone(),
            });
        }
        for (id, usage) in &self.consumptions {
            for day in (usage.first_day..=usage.last_day).step_by(usage.every_days as usize) {
                let at = minute(day, usage.minute_of_day);
                ticks.entry(at).or_default().consumptions.push(Usage {
                    schedule_id: id.clone(),
                    item_id: usage.item_id.clone(),
                    quantity: usage.quantity.clone(),
                    unit: usage.unit.clone(),
                    location: usage.location.clone(),
                    cost_center: usage.cost_center.clone(),
                });
            }
        }
        ticks.into_iter().map(|(minutes, tick)| Candidate::After {
            kind: EVENT.into(),
            minutes,
            payload: serde_json::to_value(tick).expect("warehouse facts serialize"),
        })
    }
}

pub(crate) struct Scheduled<M> {
    pub base: M,
    calendar: Option<Calendar>,
}

impl<M> Scheduled<M> {
    pub fn new(base: M, calendar: Option<Calendar>) -> Self {
        Self { base, calendar }
    }
}

impl<M: Deref> Model for Scheduled<M>
where
    M::Target: Model,
{
    fn initial(&self) -> Vec<Candidate> {
        let mut candidates = self.base.initial();
        if let Some(calendar) = &self.calendar {
            candidates.extend(calendar.candidates());
        }
        candidates
    }

    fn on_event(&self, event: &mut Event) -> Vec<Candidate> {
        if event.kind == EVENT {
            Vec::new()
        } else {
            self.base.on_event(event)
        }
    }

    fn intervention(&self, action: &str) -> Option<Intervention> {
        self.base.intervention(action)
    }

    fn diagnosis(&self) -> Value {
        self.base.diagnosis()
    }
}
