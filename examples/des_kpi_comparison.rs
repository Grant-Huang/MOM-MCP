//! Trusted single-cell experiment. The DES clock drives common order arrivals and CNC faults.
use std::collections::VecDeque;

use anyhow::{Context, Result, anyhow};
use mom_des::{Delay, Model, Rule, Timeline};
use mom_model_cnc::Cnc;
use serde::Serialize;
use serde_json::{Value, json};

const SEED: u64 = 43;
const DAY: u64 = 1_440;
const END: u64 = 7 * DAY;
const QTY: u64 = 10;
const IDEAL_MINUTES: u64 = 135;
const REWORK_MINUTES: u64 = 60;
const DUE_AFTER: u64 = 780;
const STARTING_STOCK: u64 = 90;
const DAILY_RECEIPT: u64 = 70;

#[derive(Clone, Copy)]
struct Profile {
    name: &'static str,
    shortage: bool,
    faults: bool,
    rework: bool,
}

const PROFILES: [Profile; 5] = [
    Profile {
        name: "normal",
        shortage: false,
        faults: false,
        rework: false,
    },
    Profile {
        name: "shortage",
        shortage: true,
        faults: false,
        rework: false,
    },
    Profile {
        name: "faults",
        shortage: false,
        faults: true,
        rework: false,
    },
    Profile {
        name: "rework",
        shortage: false,
        faults: false,
        rework: true,
    },
    Profile {
        name: "combined",
        shortage: true,
        faults: true,
        rework: true,
    },
];

#[derive(Serialize)]
struct Order {
    id: usize,
    arrival: u64,
    due: u64,
    reserved_at: Option<u64>,
    start: Option<u64>,
    first_result_at: Option<u64>,
    first_pass: Option<bool>,
    finished_at: Option<u64>,
    rework_minutes: u64,
}

#[derive(Serialize)]
struct MachineDay {
    planned: u64,
    running: u64,
    fault: u64,
    material_wait: u64,
    idle: u64,
}

#[derive(Serialize)]
struct Interval {
    start: u64,
    end: u64,
    state: &'static str,
}

#[derive(Serialize)]
struct StockMove {
    minute: u64,
    kind: &'static str,
    order: Option<usize>,
    quantity: u64,
}

#[derive(Serialize)]
struct Run {
    name: &'static str,
    orders: Vec<Order>,
    machine: Vec<MachineDay>,
    intervals: Vec<Interval>,
    stock_moves: Vec<StockMove>,
    closing_book: u64,
    closing_reserved: u64,
}

fn common_schedule() -> Result<(Vec<u64>, Vec<Interval>)> {
    let model = Cnc::load(json!({
        "asset":"VMC-01","stop_on_alarm":true,
        "alarm_delay":{"distribution":"truncated_normal","mean_minutes":250,
                       "standard_deviation_minutes":65,"min_minutes":60},
        "repair_delay":{"distribution":"truncated_normal","mean_minutes":20,
                        "standard_deviation_minutes":5,"min_minutes":5}
    }))
    .map_err(|error| anyhow!(error))?;
    let rules = [Rule {
        event: "work_order_arrival".into(),
        repeat: true,
        delay: Delay::TruncatedNormal {
            mean_minutes: 215.0,
            standard_deviation_minutes: 26.0,
            min_minutes: 70.0,
        },
    }];
    let mut timeline = Timeline::new(SEED, &rules, &model).map_err(|error| anyhow!(error))?;
    let mut arrivals = Vec::new();
    let mut faults = Vec::new();
    let mut down_at = None;
    for minute in 1..=END {
        let cursor = timeline.events.len();
        let result = timeline
            .advance(100, Some(1), &rules, &model)
            .map_err(|error| anyhow!(error))?;
        anyhow::ensure!(timeline.clock == minute && result == "time_budget");
        let mut repair = false;
        for event in &timeline.events[cursor..] {
            match event.kind.as_str() {
                "work_order_arrival" if minute < END => arrivals.push(event.minute),
                "cnc_equipment_stopped" => {
                    anyhow::ensure!(down_at.replace(event.minute).is_none());
                    repair = true;
                }
                "cnc_repair_completed" => {
                    let start = down_at.take().context("repair without a fault")?;
                    faults.push(Interval {
                        start,
                        end: event.minute,
                        state: "fault",
                    });
                }
                _ => {}
            }
        }
        if repair {
            timeline
                .apply(
                    model
                        .intervention("maintenance")
                        .context("CNC repair action")?,
                )
                .map_err(|error| anyhow!(error))?;
        }
    }
    if let Some(start) = down_at.filter(|&start| start < END) {
        faults.push(Interval {
            start,
            end: END,
            state: "fault",
        });
    }
    Ok((arrivals, faults))
}

fn extend_interval(records: &mut Vec<Interval>, minute: u64, state: &'static str) {
    if let Some(last) = records.last_mut().filter(|last| last.state == state) {
        last.end = minute + 1;
    } else {
        records.push(Interval {
            start: minute,
            end: minute + 1,
            state,
        });
    }
}

fn run(profile: Profile, arrivals: &[u64], faults: &[Interval]) -> Run {
    let mut orders = Vec::new();
    let mut queue = VecDeque::<usize>::new();
    let mut book = STARTING_STOCK;
    let mut reserved = 0;
    let mut stock_moves = Vec::new();
    let mut intervals = Vec::new();
    let mut days = Vec::new();
    let mut next_arrival = 0;
    let mut active: Option<(usize, u64)> = None;
    let mut machinery = MachineDay {
        planned: 0,
        running: 0,
        fault: 0,
        material_wait: 0,
        idle: 0,
    };
    for minute in 0..END {
        let day = minute / DAY;
        let shift = minute % DAY >= 480;
        let fault = profile.faults
            && faults
                .iter()
                .any(|fault| fault.start <= minute && minute < fault.end);

        // Supply and demand arrive on the same absolute clock in every profile.
        if minute % DAY == 480 && !(profile.shortage && (1..=3).contains(&day)) {
            book += DAILY_RECEIPT;
            stock_moves.push(StockMove {
                minute,
                kind: "receipt",
                order: None,
                quantity: DAILY_RECEIPT,
            });
        }
        while arrivals.get(next_arrival) == Some(&minute) {
            orders.push(Order {
                id: next_arrival + 1,
                arrival: minute,
                due: minute + DUE_AFTER,
                reserved_at: None,
                start: None,
                first_result_at: None,
                first_pass: None,
                finished_at: None,
                rework_minutes: 0,
            });
            queue.push_back(next_arrival);
            next_arrival += 1;
        }
        for &index in &queue {
            if orders[index].reserved_at.is_some() {
                continue;
            }
            if book - reserved < QTY {
                break;
            }
            orders[index].reserved_at = Some(minute);
            reserved += QTY;
            stock_moves.push(StockMove {
                minute,
                kind: "reserve",
                order: Some(index + 1),
                quantity: QTY,
            });
        }

        let state = if !shift {
            "off_shift"
        } else if fault {
            machinery.fault += 1;
            "fault"
        } else {
            if active.is_none()
                && queue
                    .front()
                    .is_some_and(|&index| orders[index].reserved_at.is_some())
            {
                let index = queue.pop_front().expect("nonempty queue");
                book -= QTY;
                reserved -= QTY;
                stock_moves.push(StockMove {
                    minute,
                    kind: "issue",
                    order: Some(index + 1),
                    quantity: QTY,
                });
                orders[index].start = Some(minute);
                active = Some((index, IDEAL_MINUTES));
            }
            if let Some((index, remaining)) = active.as_mut() {
                machinery.running += 1;
                let order = &mut orders[*index];
                if order.first_pass == Some(false) {
                    order.rework_minutes += 1;
                }
                *remaining -= 1;
                if *remaining == 0 {
                    if order.first_pass.is_none() {
                        let pass = !(profile.rework && order.id.is_multiple_of(4));
                        order.first_pass = Some(pass);
                        order.first_result_at = Some(minute + 1);
                        if !pass {
                            *remaining = REWORK_MINUTES;
                        }
                    }
                    if *remaining == 0 {
                        order.finished_at = Some(minute + 1);
                        active = None;
                    }
                }
                "running"
            } else if queue.is_empty() {
                machinery.idle += 1;
                "idle"
            } else {
                machinery.material_wait += 1;
                "material_wait"
            }
        };
        if shift {
            machinery.planned += 1;
        }
        extend_interval(&mut intervals, minute, state);
        if (minute + 1) % DAY == 0 {
            days.push(std::mem::replace(
                &mut machinery,
                MachineDay {
                    planned: 0,
                    running: 0,
                    fault: 0,
                    material_wait: 0,
                    idle: 0,
                },
            ));
        }
    }
    Run {
        name: profile.name,
        orders,
        machine: days,
        intervals,
        stock_moves,
        closing_book: book,
        closing_reserved: reserved,
    }
}

fn main() -> Result<()> {
    let (arrivals, faults) = common_schedule()?;
    let schedules: Vec<_> = PROFILES
        .into_iter()
        .map(|profile| run(profile, &arrivals, &faults))
        .collect();
    let evidence: Value = json!({
        "minutes": END, "day_minutes": DAY, "qty": QTY,
        "opening_stock": STARTING_STOCK, "ideal_seconds_per_piece": IDEAL_MINUTES * 60 / QTY,
        "rework_minutes": REWORK_MINUTES, "fault_calendar": faults, "runs": schedules,
    });
    serde_json::to_writer(std::io::stdout().lock(), &evidence)?;
    Ok(())
}
