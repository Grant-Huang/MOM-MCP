use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    inventory::{LOCATIONS, parse_quantity},
    mes::{self, Setup},
    scenario::{Rejection, identifier, reject},
    world_analysis::Plan,
};

pub(crate) const SCHEMA: &str = include_str!("warehouse/schema.sql");
pub(crate) const NAMES: [&str; 5] = [
    "read_warehouse_overview",
    "read_stock_position",
    "read_inventory_window",
    "read_material_readiness",
    "read_inventory_cycle_count",
];
const MAX_WINDOW: u64 = 7 * 1440;
const MINUTES_PER_DAY: f64 = 1440.0;

fn parse_signed(value: &str) -> Option<i64> {
    let negative = value.starts_with('-');
    let raw = value.strip_prefix('-').unwrap_or(value);
    let milli = if raw == "0" {
        0
    } else {
        crate::inventory::parse_quantity(raw)?
    };
    Some(if negative { -milli } else { milli })
}

fn quantity(value: i64) -> String {
    if value >= 0 {
        crate::inventory::quantity(value)
    } else {
        let magnitude = value.unsigned_abs();
        let whole = magnitude / 1000;
        let fraction = magnitude % 1000;
        if fraction == 0 {
            format!("-{whole}")
        } else {
            format!("-{whole}.{fraction:03}")
                .trim_end_matches('0')
                .to_owned()
        }
    }
}

fn parse_nonnegative(value: &str) -> Option<i64> {
    if value == "0" {
        Some(0)
    } else {
        parse_quantity(value)
    }
}

pub(crate) fn is_read(name: &str) -> bool {
    NAMES.contains(&name)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub legacy_raw: Option<StockKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cycle_counts: Vec<CycleCount>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub item_categories: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity_abc: Option<QuantityAbcThresholds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock_policy: Option<crate::stock_policy::StockPolicy>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuantityAbcThresholds {
    pub a_through: f64,
    pub b_through: f64,
}

impl QuantityAbcThresholds {
    pub(crate) fn valid(self) -> bool {
        self.a_through > 0.0 && self.b_through > self.a_through && self.b_through < 1.0
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct StockKey {
    pub item_id: String,
    pub revision: i64,
    pub unit: String,
    pub location: String,
}

impl StockKey {
    fn valid(&self) -> bool {
        identifier(&self.item_id)
            && self.revision > 0
            && identifier(&self.unit)
            && LOCATIONS.contains(&self.location.as_str())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CycleCount {
    count_id: String,
    key: StockKey,
    minute: u64,
    /// Exactly one of the two: a fixed count, or the signed difference this simulated
    /// count finds against the book frozen at its minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    variance: Option<String>,
}

impl CycleCount {
    fn valid_quantity(&self) -> bool {
        match (&self.counted, &self.variance) {
            (Some(counted), None) => parse_nonnegative(counted),
            (None, Some(variance)) => parse_signed(variance),
            _ => None,
        }
        .is_some_and(|n| self.key.unit != "each" || n % 1000 == 0)
    }

    /// Unknown while a registered difference has no book to apply to. Stock cannot be negative.
    fn counted(&self, book: Option<i64>) -> Option<i64> {
        match &self.variance {
            Some(variance) => {
                let variance = parse_signed(variance).expect("validated cycle count");
                book.map(|book| book.saturating_add(variance).max(0))
            }
            None => self.counted.as_deref().and_then(parse_nonnegative),
        }
    }
}

impl Config {
    pub(crate) fn validate(&self, setup: Option<&Setup>) -> anyhow::Result<()> {
        if let Some(raw) = &self.legacy_raw {
            anyhow::ensure!(
                raw.valid() && raw.unit == "each" && setup.is_some(),
                "legacy warehouse stock requires manufacturing and a valid piece position"
            );
            anyhow::ensure!(
                !setup
                    .and_then(|s| s.automatic_inspection.as_ref())
                    .is_some_and(|i| i.item_id == raw.item_id)
                    && !setup
                        .and_then(|s| s.product_mix.as_ref())
                        .is_some_and(|mix| mix.contains(&raw.item_id)),
                "legacy raw material and finished output must be different items"
            );
        }
        for (item, category) in &self.item_categories {
            anyhow::ensure!(
                identifier(item) && identifier(category),
                "invalid warehouse item category"
            );
        }
        if let Some(thresholds) = self.quantity_abc {
            anyhow::ensure!(thresholds.valid(), "invalid quantity ABC thresholds");
        }
        if let Some(policy) = &self.stock_policy {
            policy.validate()?;
        }
        let mut counts = BTreeSet::new();
        for count in &self.cycle_counts {
            anyhow::ensure!(
                identifier(&count.count_id)
                    && counts.insert(&count.count_id)
                    && count.key.valid()
                    && count.minute <= i64::MAX as u64
                    && count.valid_quantity(),
                "invalid warehouse count observation"
            );
        }
        Ok(())
    }
}

pub(crate) fn begin_postings(tx: &Transaction<'_>, run: &str, minute: u64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO warehouse_advancing VALUES (?1,?2)",
        params![run, minute as i64],
    )?;
    Ok(())
}

pub(crate) fn finish_postings(tx: &Transaction<'_>, run: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM warehouse_advancing WHERE run=?1", [run])?;
    Ok(())
}

pub(crate) fn confirm_due_counts(
    tx: &Transaction<'_>,
    run: &str,
    site: &str,
    config: &Config,
    setup: Option<&Setup>,
    clock: u64,
    events: &[mom_des::Event],
) -> anyhow::Result<()> {
    let mut due = false;
    for count in config
        .cycle_counts
        .iter()
        .filter(|count| count.minute <= clock)
    {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM warehouse_cycle_count_freezes WHERE run=?1 AND count_id=?2)",
            params![run, count.count_id],
            |row| row.get(0),
        )?;
        if !exists {
            due = true;
            break;
        }
    }
    if !due {
        return Ok(());
    }
    let cursor: i64 = tx.query_row(
        "SELECT cursor FROM scenario_runs WHERE id=?1",
        [run],
        |row| row.get(0),
    )?;
    let reader = Run {
        id: run,
        site,
        clock,
        business_cursor: cursor,
        config,
        setup,
        shared_smt: None,
        orders: &[],
        plan: None,
        events,
    };
    let positions = reader.positions(tx)?;
    for count in config
        .cycle_counts
        .iter()
        .filter(|count| count.minute <= clock)
    {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM warehouse_cycle_count_freezes WHERE run=?1 AND count_id=?2)",
            params![run, count.count_id],
            |row| row.get(0),
        )?;
        if exists {
            continue;
        }
        let position = positions.get(&count.key);
        let on_time = count.minute == clock;
        let ordered = on_time
            && position.is_some_and(|position| position.confirmation_order_complete(count.minute));
        let book = ordered
            .then(|| {
                position
                    .and_then(|position| position.book_through_confirmation(count.minute, cursor))
            })
            .flatten();
        let counted = count.counted(book);
        let before = book.and_then(|book| {
            position
                .and_then(|position| position.book_through_confirmation(0, cursor))
                .map(|opening| book - opening)
        });
        let book_variance = (count.minute == clock)
            .then(|| {
                position.and_then(|position| {
                    position.window(0, count.minute, clock)["book_variance"]
                        .as_str()
                        .and_then(parse_signed)
                })
            })
            .flatten();
        let status = if book.is_some() {
            "frozen"
        } else {
            "insufficient_commit_order"
        };
        tx.execute(
            "INSERT INTO warehouse_cycle_count_freezes
             (run,count_id,site,minute,confirmation_cursor,counted,book,physical_variance,movements_before_count,book_variance,status)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                run,
                count.count_id,
                site,
                count.minute as i64,
                cursor,
                // The column is required and never read back; the status says it is unknown.
                counted.unwrap_or(0),
                book,
                counted.zip(book).map(|(counted, book)| counted - book),
                before,
                book_variance,
                status
            ],
        )?;
    }
    Ok(())
}

fn cycle_count_corrections(
    tx: &Transaction<'_>,
    run: &str,
    key: &StockKey,
    confirmation_cursor: i64,
) -> anyhow::Result<Vec<Value>> {
    let mut corrections = Vec::new();
    let args = params![
        run,
        key.item_id,
        key.revision,
        key.unit,
        key.location,
        confirmation_cursor
    ];
    let mut transfers = tx.prepare(
        "SELECT r.original, r.reversal, reversal.posted_cursor
         FROM stock_transfer_reversals r
         JOIN stock_transfers original ON original.run=r.run AND original.transfer=r.original
         JOIN stock_transfers reversal ON reversal.run=r.run AND reversal.transfer=r.reversal
         JOIN stock_lot_origins s ON s.run=original.run AND s.lot=original.lot
         WHERE r.run=?1 AND s.item=?2 AND s.revision=?3 AND s.unit=?4
           AND (original.source=?5 OR original.destination=?5)
           AND original.posted_cursor IS NOT NULL AND original.posted_cursor<=?6
           AND reversal.posted_cursor IS NOT NULL AND reversal.posted_cursor>?6",
    )?;
    let rows = transfers.query_map(args, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            "transfer_reversal",
        ))
    })?;
    for row in rows {
        let (original, reversal, cursor, kind) = row?;
        corrections.push((cursor, reversal, original, kind));
    }
    let mut receipts = tx.prepare(
        "SELECT r.receipt, r.reversal, r.reversed_cursor
         FROM stock_receipt_reversals r
         JOIN stock_receipts s ON s.run=r.run AND s.receipt=r.receipt
         WHERE r.run=?1 AND s.item=?2 AND s.revision=?3 AND s.unit=?4 AND s.location=?5
           AND s.posted_cursor IS NOT NULL AND s.posted_cursor<=?6
           AND r.reversed_cursor>?6",
    )?;
    let rows = receipts.query_map(args, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            "receipt_reversal",
        ))
    })?;
    for row in rows {
        let (original, reversal, cursor, kind) = row?;
        corrections.push((cursor, reversal, original, kind));
    }
    let mut operations = tx.prepare(
        "SELECT r.original, r.reversal, r.kind, r.reversed_cursor
         FROM stock_operation_reversals r
         JOIN stock_lot_origins s ON s.run=r.run AND s.lot=r.lot
         WHERE r.run=?1 AND s.item=?2 AND s.revision=?3 AND s.unit=?4 AND r.location=?5
           AND r.reversed_cursor>?6
           AND (
             (r.kind='issue' AND EXISTS(
                SELECT 1 FROM stock_operation_issues i
                WHERE i.run=r.run AND i.reservation=r.original AND i.issued_cursor<=?6))
             OR (r.kind='return' AND EXISTS(
                SELECT 1 FROM stock_operation_returns t
                WHERE t.run=r.run AND t.movement=r.original AND t.returned_cursor<=?6))
           )",
    )?;
    let rows = operations.query_map(args, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let (original, reversal, kind, cursor) = row?;
        let kind = if kind == "return" {
            "return_reversal"
        } else {
            "issue_reversal"
        };
        corrections.push((cursor, reversal, original, kind));
    }
    corrections.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    Ok(corrections
        .into_iter()
        .map(|(_, reversal, original, kind)| {
            json!({
                "reversal_id": reversal,
                "reverses_movement_id": original,
                "kind": kind
            })
        })
        .collect())
}

#[derive(Clone, Copy)]
enum Kind {
    Receipt,
    Issue,
    Return,
    TransferIn,
    TransferOut,
    Adjustment,
    IssueReversal,
    ReturnReversal,
    ReceiptReversal,
}

impl Kind {
    fn read(kind: &str) -> Self {
        match kind {
            "receipt" => Self::Receipt,
            "issue" => Self::Issue,
            "return" => Self::Return,
            "transfer_in" => Self::TransferIn,
            "transfer_out" => Self::TransferOut,
            "issue_reversal" => Self::IssueReversal,
            "return_reversal" => Self::ReturnReversal,
            "receipt_reversal" => Self::ReceiptReversal,
            _ => Self::Adjustment,
        }
    }
}

struct Movement {
    minute: Option<u64>,
    amount: i64,
    kind: Kind,
    cursor: Option<i64>,
}

struct Lot {
    id: Option<String>,
    on_hand: i64,
    reserved: i64,
    quality_held: i64,
    arrival: Option<u64>,
    pending: i64,
    isolated: bool,
    affected_orders: Vec<String>,
}

#[derive(Default)]
struct Position {
    lots: Vec<Lot>,
    movements: Vec<Movement>,
    opening_balance: i64,
    complete: bool,
}

impl Position {
    fn on_hand(&self) -> i64 {
        self.lots.iter().map(|lot| lot.on_hand).sum()
    }

    fn book(&self, minute: u64) -> Option<i64> {
        self.complete.then_some(())?;
        let mut book = self.opening_balance;
        for movement in &self.movements {
            if movement.minute? <= minute {
                book += movement.amount;
            }
        }
        Some(book)
    }

    fn book_through_confirmation(&self, minute: u64, cursor: i64) -> Option<i64> {
        self.complete.then_some(())?;
        let mut book = self.opening_balance;
        for movement in &self.movements {
            let movement_minute = movement.minute?;
            let movement_cursor = movement.cursor?;
            if movement_minute <= minute && movement_cursor <= cursor {
                book += movement.amount;
            }
        }
        Some(book)
    }

    fn confirmation_order_complete(&self, minute: u64) -> bool {
        self.complete
            && self.movements.iter().all(|movement| {
                movement
                    .minute
                    .is_none_or(|movement_minute| movement_minute > minute)
                    || (movement.minute.is_some() && movement.cursor.is_some())
            })
    }

    fn window(&self, from: u64, to: u64, clock: u64) -> Value {
        let opening = self.book(from);
        let projected_closing = self.book(to);
        let closing = if self.complete && to == clock {
            Some(self.on_hand())
        } else {
            projected_closing
        };
        let mut totals = [0_i64; 6];
        for movement in &self.movements {
            if movement
                .minute
                .is_some_and(|minute| from < minute && minute <= to)
            {
                let index = match movement.kind {
                    Kind::IssueReversal | Kind::ReturnReversal | Kind::ReceiptReversal => {
                        Kind::Adjustment as usize
                    }
                    _ => movement.kind as usize,
                };
                totals[index] += movement.amount;
            }
        }
        let q = |index: usize| opening.map(|_| quantity(totals[index]));
        let variance = (to == clock)
            .then_some(())
            .and_then(|_| Some(quantity(opening? + totals.iter().sum::<i64>() - closing?)));
        json!({"opening":opening.map(quantity),"received":q(0),
            "issued":opening.map(|_| quantity(-totals[1])),"returned":q(2),
            "transferred_in":q(3),"transferred_out":opening.map(|_| quantity(-totals[4])),
            "adjustments":q(5),"closing":closing.map(quantity),"book_variance":variance,
            "closing_is_ledger_balance":to == clock && self.complete,
            "undated_movements":self.movements.iter().filter(|movement| movement.minute.is_none()).count()})
    }

    fn view(&self, key: &StockKey, from: u64, to: u64, clock: u64) -> Value {
        let on_hand = self.on_hand();
        let reserved = self.lots.iter().map(|lot| lot.reserved).sum::<i64>();
        let held = self.lots.iter().map(|lot| lot.quality_held).sum::<i64>();
        let available = self.complete.then_some(on_hand - reserved - held);
        let consumption = self.book(from).map(|_| {
            self.movements
                .iter()
                .filter(|movement| {
                    matches!(
                        movement.kind,
                        Kind::Issue | Kind::Return | Kind::IssueReversal | Kind::ReturnReversal
                    ) && movement
                        .minute
                        .is_some_and(|minute| from < minute && minute <= to)
                })
                .map(|m| -m.amount)
                .sum::<i64>()
        });
        let coverage = available
            .zip(consumption)
            .filter(|(_, use_qty)| to == clock && to > from && *use_qty > 0)
            .map(|(qty, used)| {
                qty.max(0) as f64 * (to - from) as f64 / MINUTES_PER_DAY / used as f64
            });
        let mut age = [0_i64; 4];
        let batches: Vec<_> = self.lots.iter().filter(|lot| lot.on_hand != 0).map(|lot| {
            let minutes = lot.arrival.and_then(|arrival| clock.checked_sub(arrival));
            let bucket = match minutes {
                None => 3,
                Some(minutes) if minutes < 1440 => 0,
                Some(minutes) if minutes < MAX_WINDOW => 1,
                Some(_) => 2,
            };
            age[bucket] += lot.on_hand;
            json!({"lot_id":lot.id,"on_hand":quantity(lot.on_hand),"reserved":quantity(lot.reserved),
                "pending_inspection":quantity(lot.pending),"isolated":lot.isolated,
                "quality_held":quantity(lot.quality_held),"affected_work_orders":lot.affected_orders,
                "available":self.complete.then(|| quantity(lot.on_hand-lot.reserved-lot.quality_held)),
                "arrival_minute":lot.arrival,"age_minutes":minutes})
        }).collect();
        json!({"position":key,"as_of_minute":clock,"on_hand":self.complete.then(|| quantity(on_hand)),
            "reserved":self.complete.then(|| quantity(reserved)),"quality_held":self.complete.then(|| quantity(held)),
            "available":available.map(quantity),"negative_on_hand":self.complete.then_some(on_hand < 0),
            "negative_available":available.map(|n| n < 0),"coverage_days":coverage,
            "age":self.complete.then(|| json!({
                "under_one_day":quantity(age[0]),"one_to_seven_days":quantity(age[1]),
                "seven_days_or_more":quantity(age[2]),"unknown":quantity(age[3])})),
            "batches":batches,"window":self.window(from,to,clock)})
    }
}

pub(crate) struct Run<'a> {
    pub id: &'a str,
    pub site: &'a str,
    pub clock: u64,
    pub business_cursor: i64,
    pub config: &'a Config,
    pub setup: Option<&'a Setup>,
    pub shared_smt: Option<&'a crate::smt::Setup>,
    pub orders: &'a [String],
    pub plan: Option<&'a Plan>,
    pub events: &'a [mom_des::Event],
}

/// Ledger slice used by inventory-operation reads. Quantities stay in thousandths.
pub(crate) struct OperationFact {
    pub item_id: String,
    pub revision: i64,
    pub unit: String,
    pub location: String,
    pub category: Option<String>,
    pub consumption_known: bool,
    pub complete: bool,
    pub opening: Option<i64>,
    pub closing: Option<i64>,
    pub on_hand: i64,
    pub reserved: i64,
    pub quality_held: i64,
    pub available: Option<i64>,
    pub received: i64,
    pub issued: i64,
    pub returned: i64,
    pub transferred_in: i64,
    pub transferred_out: i64,
    pub adjustments: i64,
    pub book_variance: Option<i64>,
    pub movements: Vec<(Option<u64>, i64, &'static str)>,
    pub last_consumption_minute: Option<u64>,
}

impl Run<'_> {
    pub(crate) fn operation_facts(
        &self,
        tx: &Transaction<'_>,
        from: u64,
        to: u64,
    ) -> anyhow::Result<Vec<OperationFact>> {
        let positions = self.positions(tx)?;
        let mut facts = Vec::new();
        for (key, position) in positions {
            let window = position.window(from, to, self.clock);
            let parse = |name: &str| window[name].as_str().and_then(parse_signed);
            let reserved = position.lots.iter().map(|lot| lot.reserved).sum::<i64>();
            let held = position
                .lots
                .iter()
                .map(|lot| lot.quality_held)
                .sum::<i64>();
            let on_hand = position.on_hand();
            let mut last_consumption = None;
            let movements = position
                .movements
                .iter()
                .map(|movement| {
                    let kind = match movement.kind {
                        Kind::Receipt => "receipt",
                        Kind::Issue => "issue",
                        Kind::Return => "return",
                        Kind::TransferIn => "transfer_in",
                        Kind::TransferOut => "transfer_out",
                        Kind::Adjustment => "adjustment",
                        Kind::IssueReversal => "issue_reversal",
                        Kind::ReturnReversal => "return_reversal",
                        Kind::ReceiptReversal => "receipt_reversal",
                    };
                    if matches!(
                        movement.kind,
                        Kind::Issue | Kind::Return | Kind::IssueReversal | Kind::ReturnReversal
                    ) && movement.minute.is_some_and(|minute| minute <= self.clock)
                    {
                        last_consumption = movement.minute.max(last_consumption);
                    }
                    (movement.minute, movement.amount, kind)
                })
                .collect();
            facts.push(OperationFact {
                item_id: key.item_id.clone(),
                revision: key.revision,
                unit: key.unit,
                location: key.location,
                category: self.config.item_categories.get(&key.item_id).cloned(),
                consumption_known: position.complete,
                complete: position.complete,
                opening: position.book(from),
                closing: window["closing"]
                    .as_str()
                    .and_then(|value| parse_signed(value)),
                on_hand,
                reserved,
                quality_held: held,
                available: position.complete.then_some(on_hand - reserved - held),
                received: parse("received").unwrap_or(0),
                issued: parse("issued").unwrap_or(0),
                returned: parse("returned").unwrap_or(0),
                transferred_in: parse("transferred_in").unwrap_or(0),
                transferred_out: parse("transferred_out").unwrap_or(0),
                adjustments: parse("adjustments").unwrap_or(0),
                book_variance: window["book_variance"].as_str().and_then(parse_signed),
                movements,
                last_consumption_minute: last_consumption,
            });
        }
        Ok(facts)
    }

    fn positions(&self, tx: &Transaction<'_>) -> anyhow::Result<BTreeMap<StockKey, Position>> {
        let mut positions = BTreeMap::<StockKey, Position>::new();
        let mut stock = tx.prepare(include_str!("warehouse/lots.sql"))?;
        let mut rows = stock.query([self.id])?;
        while let Some(row) = rows.next()? {
            let key = stock_key(row)?;
            let position = positions.entry(key).or_default();
            position.complete = true;
            position.lots.push(Lot {
                id: row.get(4)?,
                on_hand: row.get(5)?,
                reserved: row.get(6)?,
                quality_held: row.get(7)?,
                arrival: row.get::<_, Option<i64>>(8)?.map(|n| n as u64),
                pending: row.get(9)?,
                isolated: row.get(10)?,
                affected_orders: serde_json::from_str(&row.get::<_, String>(11)?)?,
            });
        }
        let mut ledger = tx.prepare(include_str!("warehouse/movements.sql"))?;
        let mut rows = ledger.query([self.id])?;
        while let Some(row) = rows.next()? {
            let key = stock_key(row)?;
            let position = positions.entry(key).or_default();
            position.complete = true;
            position.movements.push(Movement {
                amount: row.get(4)?,
                kind: Kind::read(row.get::<_, String>(5)?.as_str()),
                cursor: row.get(6)?,
                minute: row.get::<_, Option<i64>>(7)?.map(|n| n as u64),
            });
        }
        if let Some(raw) = &self.config.legacy_raw
            && let Some(setup) = self.setup
        {
            let evidence = mes::warehouse_raw(tx, self.id, setup, self.orders)?;
            if let Some(position) = positions.get_mut(raw) {
                // The legacy pool and lot ledger may describe the same stock.
                position.complete = false;
            } else {
                let event_minutes = self
                    .events
                    .iter()
                    .map(|event| (event.cursor, event.minute))
                    .collect::<BTreeMap<_, _>>();
                let mut stamps = tx.prepare(
                    "SELECT through_cursor,minute FROM warehouse_commit_minutes WHERE run=?1",
                )?;
                let commit_minutes = stamps
                    .query_map([self.id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? as u64))
                    })?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
                let movements = evidence
                    .ledger
                    .iter()
                    .filter_map(|entry| {
                        let (kind, amount) = match entry["kind"].as_str()? {
                            "receipt" if entry["batch"] == "LOT-1" => {
                                (Kind::Receipt, entry["delta"].as_i64()?)
                            }
                            "consumption" if entry["batch"] == "LOT-1" => {
                                (Kind::Issue, entry["delta"].as_i64()?)
                            }
                            "reversal"
                                if entry["batch"] == "LOT-1" && entry["delta"].as_i64()? > 0 =>
                            {
                                (Kind::IssueReversal, entry["delta"].as_i64()?)
                            }
                            _ => return None,
                        };
                        let minute = entry["minute"]
                            .as_u64()
                            .or_else(|| {
                                event_minutes
                                    .get(&(entry["event_cursor"].as_u64()? as usize))
                                    .copied()
                            })
                            .or_else(|| {
                                commit_minutes
                                    .range(entry["cursor"].as_i64()?..)
                                    .next()
                                    .map(|(_, minute)| *minute)
                            });
                        Some(Movement {
                            kind,
                            amount: amount * 1000,
                            minute,
                            cursor: entry["cursor"].as_i64(),
                        })
                    })
                    .collect();
                positions.insert(
                    raw.clone(),
                    Position {
                        complete: true,
                        opening_balance: setup.initial_stock as i64 * 1000,
                        movements,
                        lots: vec![Lot {
                            id: Some("LOT-1".into()),
                            on_hand: evidence.on_hand,
                            reserved: evidence.reserved,
                            quality_held: evidence.quality_held,
                            arrival: None,
                            pending: 0,
                            isolated: evidence.held,
                            affected_orders: Vec::new(),
                        }],
                    },
                );
            }
        }
        Ok(positions)
    }

    pub(crate) fn read(
        &self,
        tx: &Transaction<'_>,
        name: &str,
        args: &Map<String, Value>,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        let to = args
            .get("to_minute")
            .and_then(Value::as_u64)
            .unwrap_or(self.clock);
        let from = args
            .get("from_minute")
            .and_then(Value::as_u64)
            .unwrap_or(to.saturating_sub(MAX_WINDOW));
        if to > self.clock {
            return Ok(Err(reject("INVALID_ARGUMENT", "to_minute")));
        }
        if from > to || to - from > MAX_WINDOW {
            return Ok(Err(reject("INVALID_ARGUMENT", "from_minute")));
        }
        let after = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        if after > 0
            && (args.get("at_business_cursor").and_then(Value::as_i64)
                != Some(self.business_cursor)
                || args.get("at_committed_minute").and_then(Value::as_u64) != Some(self.clock))
        {
            return Ok(Err(reject("INVALID_CURSOR", "offset")));
        }
        let matches = |key: &StockKey| {
            args.get("item_id")
                .and_then(Value::as_str)
                .is_none_or(|item| item == key.item_id)
                && args
                    .get("location")
                    .and_then(Value::as_str)
                    .is_none_or(|location| location == key.location)
        };
        let positions = self.positions(tx)?;
        let mut items =
            if name == "read_material_readiness" {
                if args.contains_key("location") {
                    return Ok(Err(reject("INVALID_ARGUMENT", "location")));
                }
                self.orders(tx, args, &positions)?
            } else if name == "read_inventory_cycle_count" {
                let mut rows = Vec::new();
                for count in self.config.cycle_counts.iter().filter(|count| {
                    count.minute >= from && count.minute <= to && matches(&count.key)
                }) {
                    rows.push(self.cycle_count_row(tx, count, from, &positions)?);
                }
                rows
            } else {
                positions
                    .iter()
                    .filter(|(key, _)| matches(key))
                    .map(|(key, position)| {
                        if name == "read_inventory_window" {
                            json!({"position":key,"window":position.window(from,to,self.clock)})
                        } else {
                            position.view(key, from, to, self.clock)
                        }
                    })
                    .collect::<Vec<_>>()
            };
        if after > items.len() {
            return Ok(Err(reject("INVALID_CURSOR", "offset")));
        }
        let count = items.len();
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
        items = items.into_iter().skip(after).take(limit).collect();
        let mut data = json!({"ok":true,"run_id":self.id,"site_id":self.site,
            "committed_minute":self.clock,"business_cursor":self.business_cursor,"from_minute":from,"to_minute":to,
            "items":items,"next_offset":(after+limit<count).then_some(after+limit)});
        if name == "read_warehouse_overview" {
            let mut summary_by_unit = BTreeMap::<&str, (usize, Option<[i64; 3]>)>::new();
            for (key, position) in positions.iter().filter(|(key, _)| matches(key)) {
                let (count, totals) = summary_by_unit
                    .entry(&key.unit)
                    .or_insert((0, Some([0; 3])));
                *count += 1;
                *totals = totals
                    .filter(|_| position.complete)
                    .map(|[on_hand, reserved, held]| {
                        [
                            on_hand + position.on_hand(),
                            reserved + position.lots.iter().map(|lot| lot.reserved).sum::<i64>(),
                            held + position
                                .lots
                                .iter()
                                .map(|lot| lot.quality_held)
                                .sum::<i64>(),
                        ]
                    });
            }
            data["summary_by_unit"] = json!(summary_by_unit.into_iter().map(|(unit, (count, totals))| {
                json!({"unit":unit,"positions":count,"on_hand":totals.map(|n| quantity(n[0])),
                    "reserved":totals.map(|n| quantity(n[1])),"quality_held":totals.map(|n| quantity(n[2])),
                    "available":totals.map(|n| quantity(n[0]-n[1]-n[2]))})
            }).collect::<Vec<_>>());
            // 过账计数是全局口径（事件表无物料/库位维度）：按物料或库位筛选时明确返回 null，
            // 不把全局值冒充筛选结果，与「无法统计」和「真实零值」可区分（#413）。
            let (posted, rejected): (i64, i64) = tx.query_row(
                "SELECT COUNT(*) FILTER (WHERE status='posted'), COUNT(*) FILTER (WHERE status='rejected')
                 FROM warehouse_event_postings WHERE run=?1 AND minute>?2 AND minute<=?3",
                params![self.id, from as i64, to as i64], |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            data["calendar_postings"] =
                if args.contains_key("item_id") || args.contains_key("location") {
                    Value::Null
                } else {
                    json!({"posted":posted,"rejected":rejected})
                };
            let orders = self.orders(tx, args, &positions)?;
            data["blocked_orders"] = json!(
                orders
                    .iter()
                    .filter(|order| order["blocked"] == true)
                    .count()
            );
        }
        Ok(Ok(data))
    }

    fn cycle_count_row(
        &self,
        tx: &Transaction<'_>,
        count: &CycleCount,
        from: u64,
        positions: &BTreeMap<StockKey, Position>,
    ) -> anyhow::Result<Value> {
        let freeze = tx
            .query_row(
                "SELECT confirmation_cursor,book,physical_variance,movements_before_count,book_variance,status
                 FROM warehouse_cycle_count_freezes
                 WHERE run=?1 AND count_id=?2 AND site=?3",
                params![self.id, count.count_id, self.site],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        let (book, variance, before, book_variance, status, corrections) = match freeze {
            Some((cursor, book, variance, _before, book_variance, status))
                if status == "frozen" =>
            {
                let before = book.and_then(|book| {
                    positions.get(&count.key).and_then(|position| {
                        position
                            .book_through_confirmation(from, cursor)
                            .map(|opening| book - opening)
                    })
                });
                (
                    book,
                    variance,
                    before,
                    book_variance
                        .map(quantity)
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                    "frozen",
                    cycle_count_corrections(tx, self.id, &count.key, cursor)?,
                )
            }
            Some(_) | None => (
                None,
                None,
                None,
                Value::Null,
                "insufficient_commit_order",
                Vec::new(),
            ),
        };
        Ok(json!({
            "count_id": count.count_id,
            "position": count.key,
            "minute": count.minute,
            "counted": count.counted(book).map(quantity),
            "book": book.map(quantity),
            "physical_variance": variance.map(quantity),
            "movements_before_count": before.map(quantity),
            "book_variance": book_variance,
            "confirmation_basis": "frozen_at_confirmation",
            "order_status": status,
            "corrections": corrections
        }))
    }

    fn orders(
        &self,
        tx: &Transaction<'_>,
        args: &Map<String, Value>,
        positions: &BTreeMap<StockKey, Position>,
    ) -> anyhow::Result<Vec<Value>> {
        let candidates = if let Some(setup) = self.setup {
            mes::warehouse_orders(tx, self.id, setup, self.orders)?
        } else if let Some(setup) = self.shared_smt {
            let mut candidates = Vec::new();
            for id in self.orders {
                let status = crate::smt::work_order_status(tx, self.id, setup, id)?;
                if status == "complete" {
                    continue;
                }
                candidates.push(mes::WarehouseOrder {
                    id: id.clone(),
                    priority: 0,
                    frozen: status == "released",
                    legacy: None,
                    planned: crate::smt::planned_units(setup, id)
                        + crate::smt::rework_units(tx, self.id, setup, id)?,
                });
            }
            candidates
        } else {
            Vec::new()
        };
        let mut rows = Vec::new();
        for order in candidates {
            if args
                .get("work_order")
                .and_then(Value::as_str)
                .is_some_and(|id| id != order.id)
            {
                continue;
            }
            let lines = if order.frozen {
                let available = |item: &str, revision: i64, unit: &str| {
                    let mut matching = positions
                        .iter()
                        .filter(|(key, _)| {
                            key.item_id == item && key.revision == revision && key.unit == unit
                        })
                        .peekable();
                    matching.peek()?;
                    matching.try_fold(0, |sum, (_, p)| {
                        p.complete.then(|| {
                            sum + p.on_hand()
                                - p.lots
                                    .iter()
                                    .map(|lot| lot.reserved + lot.quality_held)
                                    .sum::<i64>()
                        })
                    })
                };
                match crate::inventory::warehouse_requirements(
                    tx,
                    self.id,
                    &order.id,
                    order.planned,
                    available,
                )? {
                    Ok(value) => value["requirements"].as_array().cloned(),
                    Err(_) => None,
                }
            } else {
                self.config.legacy_raw.as_ref().zip(order.legacy).map(|(key, legacy)| {
                    vec![json!({"item_id":key.item_id,"revision":key.revision,"unit":key.unit,
                        "location":key.location,"required":quantity(order.planned * 1000),
                        "reserved":quantity(legacy.own_reserved),"available":quantity(legacy.available),
                        "quality_held":quantity(legacy.quality_held),"issued":quantity(legacy.issued),
                        "shortage":quantity((order.planned * 1000-legacy.issued-legacy.own_reserved-legacy.available.max(0)).max(0))})]
                })
            };
            let lines = lines.map(|lines| {
                lines
                    .into_iter()
                    .filter(|line| {
                        args.get("item_id")
                            .and_then(Value::as_str)
                            .is_none_or(|item| line["item_id"] == item)
                    })
                    .collect::<Vec<_>>()
            });
            if args.contains_key("item_id") && lines.as_ref().is_none_or(Vec::is_empty) {
                continue;
            }
            let blocked = lines.as_ref().and_then(|lines| {
                let gaps = lines
                    .iter()
                    .map(|line| line["shortage"].as_str().map(|n| n != "0"));
                if gaps.clone().any(|gap| gap == Some(true)) {
                    Some(true)
                } else {
                    gaps.collect::<Option<Vec<_>>>().map(|_| false)
                }
            });
            if args.get("blocked_only").and_then(Value::as_bool) == Some(true)
                && blocked != Some(true)
            {
                continue;
            }
            let due = self.plan.and_then(|p| p.due_at(&order.id, self.clock));
            rows.push((
                std::cmp::Reverse(blocked),
                std::cmp::Reverse(order.priority),
                due.unwrap_or(u64::MAX),
                order.id.clone(),
                json!({"work_order":order.id,"priority":order.priority,"due_minute":due,
                    "blocked":blocked,"requirements":lines}),
            ));
        }
        rows.sort_by(|a, b| (&a.0, &a.1, &a.2, &a.3).cmp(&(&b.0, &b.1, &b.2, &b.3)));
        Ok(rows.into_iter().map(|(_, _, _, _, row)| row).collect())
    }
}

fn stock_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<StockKey> {
    Ok(StockKey {
        item_id: row.get(0)?,
        revision: row.get(1)?,
        unit: row.get(2)?,
        location: row.get(3)?,
    })
}

#[derive(Deserialize)]
struct CalendarPostings {
    #[serde(default)]
    receipts: Vec<crate::warehouse_calendar::Arrival>,
    #[serde(default)]
    replenishments: Vec<crate::warehouse_calendar::Transfer>,
    #[serde(default)]
    consumptions: Vec<crate::warehouse_calendar::Usage>,
}

fn post_arrival(
    tx: &Transaction<'_>,
    run: &str,
    reference: &str,
    arrival: &crate::warehouse_calendar::Arrival,
    cursor: i64,
    inspection_required: bool,
) -> rusqlite::Result<bool> {
    let revision: Option<i64> = tx
        .query_row(
            "SELECT r.revision FROM master_item_revisions r
         JOIN master_items i ON i.run=r.run AND i.item=r.item
         WHERE r.run=?1 AND r.item=?2 AND i.unit=?3 AND r.status='active'",
            params![run, arrival.item_id, arrival.unit],
            |row| row.get(0),
        )
        .optional()?;
    let Some((revision, amount)) = revision.zip(parse_quantity(&arrival.quantity)) else {
        return Ok(false);
    };
    if !LOCATIONS.contains(&arrival.location.as_str()) {
        return Ok(false);
    }
    tx.execute(
        "INSERT OR IGNORE INTO stock_receipts
         (run,receipt,item,revision,unit,quantity,requires_inspection,lot,location,posted_cursor)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10
         WHERE NOT EXISTS(SELECT 1 FROM stock_lot_splits WHERE run=?1 AND child=?8)",
        params![
            run,
            reference,
            arrival.item_id,
            revision,
            arrival.unit,
            amount,
            inspection_required,
            arrival.lot_id,
            arrival.location,
            cursor
        ],
    )
    .map(|n| n == 1)
}

/// Draws the oldest usable lots first. A shortage posts nothing, so the books never go
/// negative and the unmet draw stays visible as a rejected posting.
fn post_usage(
    tx: &Transaction<'_>,
    run: &str,
    reference: &str,
    usage: &crate::warehouse_calendar::Usage,
    cursor: i64,
) -> rusqlite::Result<bool> {
    let Some(mut open) = parse_quantity(&usage.quantity) else {
        return Ok(false);
    };
    let lots = tx
        .prepare(
            "SELECT s.lot,s.quantity-s.rejected FROM stock_inspected_lots s
             WHERE s.run=?1 AND s.item=?2 AND s.unit=?3 AND s.location=?4
               AND s.posted_cursor IS NOT NULL AND s.pending=0
               AND NOT EXISTS(SELECT 1 FROM stock_effective_lot_holds h WHERE h.run=s.run AND h.batch=s.lot)
             ORDER BY s.posted_cursor,s.lot",
        )?
        .query_map(
            params![run, usage.item_id, usage.unit, usage.location],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut draws = Vec::new();
    for (lot, sound) in lots {
        let free = sound - crate::reservations::lot_committed_quantity(tx, run, &lot)?;
        let take = free.min(open);
        if take > 0 {
            draws.push((lot, take));
            open -= take;
        }
        if open == 0 {
            break;
        }
    }
    if open > 0 {
        return Ok(false);
    }
    for (lot, take) in draws {
        tx.execute(
            "INSERT INTO stock_usage_issues (run,usage,lot,location,quantity,cost_center,posted_cursor)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![run, reference, lot, usage.location, take, usage.cost_center, cursor],
        )?;
    }
    Ok(true)
}

/// Scheduled draws refused for lack of stock, summed by item and location. They never reached
/// the books, so consumption in the same window understates real demand.
pub(crate) fn unfilled_usage(
    tx: &rusqlite::Connection,
    run: &str,
    events: &[mom_des::Event],
    (from, to): (u64, u64),
    (item, location): (Option<&str>, Option<&str>),
) -> anyhow::Result<Vec<Value>> {
    let rejected = tx
        .prepare(
            "SELECT reference FROM warehouse_event_postings WHERE run=?1 AND status='rejected'",
        )?
        .query_map([run], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
    let mut totals = std::collections::BTreeMap::<_, (u64, i64, u64)>::new();
    for event in events.iter().filter(|event| {
        event.kind == crate::warehouse_calendar::EVENT && (from..=to).contains(&event.minute)
    }) {
        let tick: CalendarPostings = serde_json::from_value(event.payload.clone())?;
        for (ordinal, usage) in tick.consumptions.into_iter().enumerate() {
            if !rejected.contains(&format!("CAL-U-{}-{ordinal}", event.cursor))
                || item.is_some_and(|wanted| wanted != usage.item_id)
                || location.is_some_and(|wanted| wanted != usage.location)
            {
                continue;
            }
            let quantity = crate::inventory::parse_quantity(&usage.quantity)
                .ok_or_else(|| anyhow::anyhow!("invalid scheduled quantity"))?;
            let total = totals
                .entry((usage.item_id, usage.location, usage.unit))
                .or_default();
            total.0 += 1;
            total.1 += quantity;
            total.2 = event.minute;
        }
    }
    Ok(totals
        .into_iter()
        .map(|((item, location, unit), (count, quantity, last))| {
            json!({"item_id":item,"location":location,"unit":unit,"count":count,
                "quantity":crate::inventory::quantity(quantity),"last_minute":last})
        })
        .collect())
}

pub(crate) fn project_events(
    tx: &Transaction<'_>,
    run: &str,
    events: &[mom_des::Event],
    clock: u64,
    default_inspection: Option<bool>,
) -> anyhow::Result<()> {
    for event in events
        .iter()
        .filter(|event| event.kind == crate::warehouse_calendar::EVENT)
    {
        let tick: CalendarPostings = serde_json::from_value(event.payload.clone())?;
        let key = event.cursor as i64;
        let mut cursor: i64 = tx.query_row(
            "SELECT cursor FROM scenario_runs WHERE id=?1",
            [run],
            |row| row.get(0),
        )?;
        let mut record = |ordinal: usize,
                          reference: &str,
                          commit: &dyn Fn(i64) -> rusqlite::Result<bool>|
         -> rusqlite::Result<()> {
            let done = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM warehouse_event_postings WHERE run=?1 AND event_cursor=?2 AND ordinal=?3)",
                params![run,key,ordinal as i64], |row| row.get::<_, bool>(0),
            )?;
            if done {
                return Ok(());
            }
            let posted = commit(cursor + 1)?;
            if posted {
                cursor += 1;
                tx.execute(
                    "UPDATE warehouse_advancing SET minute=?2 WHERE run=?1",
                    params![run, event.minute as i64],
                )?;
                tx.execute(
                    "UPDATE scenario_runs SET cursor=?2 WHERE id=?1",
                    params![run, cursor],
                )?;
            }
            tx.execute(
                "INSERT INTO warehouse_event_postings VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    run,
                    key,
                    ordinal as i64,
                    event.minute as i64,
                    if posted { "posted" } else { "rejected" },
                    reference
                ],
            )?;
            Ok(())
        };
        for (ordinal, arrival) in tick.receipts.iter().enumerate() {
            let reference = format!("CAL-R-{key}-{ordinal}");
            record(ordinal, &reference, &|cursor| {
                post_arrival(
                    tx,
                    run,
                    &reference,
                    arrival,
                    cursor,
                    arrival.quarantine() || default_inspection.unwrap_or(true),
                )
            })?;
        }
        for (ordinal, transfer) in tick.replenishments.iter().enumerate() {
            let reference = format!("CAL-T-{key}-{ordinal}");
            record(tick.receipts.len() + ordinal, &reference, &|cursor| {
                crate::transfers::post_scheduled(tx, run, &reference, transfer, cursor)
            })?;
        }
        let posted = tick.receipts.len() + tick.replenishments.len();
        for (ordinal, usage) in tick.consumptions.iter().enumerate() {
            let reference = format!("CAL-U-{key}-{ordinal}");
            record(posted + ordinal, &reference, &|cursor| {
                post_usage(tx, run, &reference, usage, cursor)
            })?;
        }
    }
    tx.execute(
        "UPDATE warehouse_advancing SET minute=?2 WHERE run=?1",
        params![run, clock as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mom_des::Event;
    use rusqlite::Connection;

    #[test]
    fn arrival_and_replenishment_post_once_at_the_fact_minute() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("warehouse.sqlite");
        crate::scenario::Scenarios::new(db.clone(), None).unwrap();
        let mut connection = Connection::open(db).unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute_batch(r#"
            INSERT INTO scenario_definitions VALUES ('posted-warehouse',1,'{"warehouse_plan":{}}');
            INSERT INTO scenario_runs (id,scenario,version,seed) VALUES ('warehouse','posted-warehouse',1,'43');
            INSERT INTO master_items VALUES ('warehouse','WIRE','m');
            INSERT INTO master_item_revisions VALUES ('warehouse','WIRE',1,'Wire','active');
        "#).unwrap();
        let events = [
            Event {
                cursor: 1,
                minute: 2,
                kind: crate::warehouse_calendar::EVENT.into(),
                payload: json!({
                    "receipts":[{"schedule_id":"WIRE","item_id":"WIRE","lot_id":"WIRE-1","location":"RAW-01",
                        "quantity":"4.5","unit":"m","planned_minute":2}]
                }),
            },
            Event {
                cursor: 2,
                minute: 3,
                kind: crate::warehouse_calendar::EVENT.into(),
                payload: json!({
                    "replenishments":[{"transfer_id":"MOVE","item_id":"WIRE","lot_id":"WIRE-1",
                        "from_location":"RAW-01","to_location":"RAW-02","quantity":"4.5","unit":"m"}]
                }),
            },
            Event {
                cursor: 3,
                minute: 4,
                kind: crate::warehouse_calendar::EVENT.into(),
                payload: json!({
                    "replenishments":[{"transfer_id":"REPEAT","item_id":"WIRE","lot_id":"WIRE-1",
                        "from_location":"RAW-01","to_location":"RAW-02","quantity":"4.5","unit":"m"}]
                }),
            },
        ];
        begin_postings(&tx, "warehouse", 5).unwrap();
        for _ in 0..2 {
            project_events(&tx, "warehouse", &events, 5, Some(false)).unwrap();
        }
        finish_postings(&tx, "warehouse").unwrap();
        let config = Config {
            legacy_raw: None,
            cycle_counts: vec![],
            item_categories: BTreeMap::new(),
            quantity_abc: None,
            stock_policy: None,
        };
        let run = Run {
            id: "warehouse",
            site: "SITE-A",
            clock: 5,
            business_cursor: 2,
            config: &config,
            setup: None,
            shared_smt: None,
            orders: &[],
            plan: None,
            events: &events,
        };
        let positions = run.positions(&tx).unwrap();
        assert_eq!(positions.len(), 2);
        let storage = |location: &str| {
            positions
                .iter()
                .find(|(key, _)| key.location == location)
                .unwrap()
        };
        let (key, origin) = storage("RAW-01");
        assert_eq!(origin.view(key, 0, 5, 5)["available"], "0");
        assert_eq!(origin.window(0, 5, 5)["received"], "4.5");
        assert_eq!(origin.window(0, 5, 5)["transferred_out"], "4.5");
        assert_eq!(origin.window(0, 5, 5)["book_variance"], "0");
        let (key, destination) = storage("RAW-02");
        assert_eq!(destination.view(key, 0, 5, 5)["available"], "4.5");
        assert_eq!(destination.lots[0].arrival, Some(2));
        assert_eq!(destination.book(2), Some(0));
        assert_eq!(destination.book(3), Some(4500));
        let rejected: i64 = tx
            .query_row(
                "SELECT count(*) FROM warehouse_event_postings WHERE status='rejected'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rejected, 1);
    }

    #[test]
    fn scheduled_consumption_draws_oldest_lots_and_rejects_a_shortage() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("usage.sqlite");
        crate::scenario::Scenarios::new(db.clone(), None).unwrap();
        let mut connection = Connection::open(db).unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute_batch(
            r#"
            INSERT INTO scenario_definitions VALUES ('usage',1,'{"warehouse_plan":{}}');
            INSERT INTO scenario_runs (id,scenario,version,seed) VALUES ('usage','usage',1,'43');
            INSERT INTO master_items VALUES ('usage','TOOL','each');
            INSERT INTO master_item_revisions VALUES ('usage','TOOL',1,'Tool','active');
        "#,
        )
        .unwrap();
        let tick = |cursor, minute, payload| Event {
            cursor,
            minute,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload,
        };
        let receipt = |lot: &str, quantity: &str, nonconforming: bool| {
            json!({"schedule_id":"TOOL","item_id":"TOOL","lot_id":lot,"location":"RAW-01","quantity":quantity,
                "unit":"each","planned_minute":1,
                "source":{"supplier":"SUP","supplier_lot":lot,"nonconforming":nonconforming}})
        };
        let usage = |quantity: &str| {
            json!({"consumptions":[{"schedule_id":"DRAW","item_id":"TOOL","quantity":quantity,"unit":"each",
                "location":"RAW-01","cost_center":"CC-1"}]})
        };
        let events = [
            // The quarantined lot must never be drawn, even when stock runs short.
            tick(
                1,
                1,
                json!({"receipts":[receipt("OLD","5",false),receipt("HELD","9",true),receipt("NEW","5",false)]}),
            ),
            tick(2, 2, usage("7")),
            tick(3, 3, usage("4")),
            tick(4, 4, usage("3")),
        ];
        begin_postings(&tx, "usage", 5).unwrap();
        for _ in 0..2 {
            project_events(&tx, "usage", &events, 5, Some(false)).unwrap();
        }
        finish_postings(&tx, "usage").unwrap();
        let draws = tx
            .prepare("SELECT lot,quantity,cost_center FROM stock_usage_issues ORDER BY posted_cursor,rowid")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<(String, i64, String)>>>()
            .unwrap();
        let cost = || "CC-1".to_owned();
        assert_eq!(
            draws,
            [
                ("OLD".to_owned(), 5000, cost()),
                ("NEW".to_owned(), 2000, cost()),
                ("NEW".to_owned(), 3000, cost())
            ]
        );
        let statuses = tx
            .prepare("SELECT status FROM warehouse_event_postings WHERE reference LIKE 'CAL-U-%' ORDER BY event_cursor")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        assert_eq!(statuses, ["posted", "rejected", "posted"]);
        assert_eq!(
            crate::reservations::lot_committed_quantity(&tx, "usage", "NEW").unwrap(),
            5000
        );
    }

    #[test]
    fn availability_and_age_require_stock_evidence() {
        let key = StockKey {
            item_id: "WIRE".into(),
            revision: 1,
            unit: "m".into(),
            location: "RAW-01".into(),
        };
        let missing = Position::default().view(&key, 0, 1, 1);
        assert!(missing["available"].is_null());
        assert!(missing["age"].is_null());

        let negative = Position {
            complete: true,
            lots: vec![Lot {
                id: Some("WIRE-1".into()),
                on_hand: -500,
                reserved: 0,
                quality_held: 0,
                arrival: Some(0),
                pending: 0,
                isolated: false,
                affected_orders: Vec::new(),
            }],
            ..Position::default()
        }
        .view(&key, 0, 1, 1);
        assert_eq!(negative["on_hand"], "-0.5");
        assert_eq!(negative["available"], "-0.5");
        assert_eq!(negative["negative_on_hand"], true);
        assert_eq!(negative["negative_available"], true);
        assert!(negative["coverage_days"].is_null());
    }

    #[test]
    fn a_registered_difference_needs_a_book_and_never_goes_below_zero() {
        let count = |variance: &str| CycleCount {
            count_id: "COUNT".into(),
            key: StockKey {
                item_id: "RAW".into(),
                revision: 1,
                unit: "each".into(),
                location: "RAW-01".into(),
            },
            minute: 1,
            counted: None,
            variance: Some(variance.into()),
        };
        assert_eq!(count("-3").counted(Some(10_000)), Some(7_000));
        assert_eq!(count("0").counted(Some(10_000)), Some(10_000));
        assert_eq!(count("-30").counted(Some(10_000)), Some(0));
        assert_eq!(count("-3").counted(None), None);
        assert!(count("-3").valid_quantity());
        assert!(!count("-0.5").valid_quantity());
        assert!(!count("few").valid_quantity());
    }

    #[test]
    fn missing_time_does_not_make_undated_movements_zero() {
        let position = Position {
            complete: true,
            movements: vec![Movement {
                amount: 1500,
                minute: None,
                kind: Kind::Receipt,
                cursor: None,
            }],
            ..Position::default()
        };
        let window = position.window(1, 8, 10);
        assert!(window["opening"].is_null());
        assert!(window["received"].is_null());
        assert!(window["closing"].is_null());
        assert_eq!(window["undated_movements"], 1);
        assert_eq!(quantity(-500), "-0.5");
    }
}
