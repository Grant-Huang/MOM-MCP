//! Read committed quality records without exposing the execution channel to observers.
use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{
    catalog::{Spec, object, text},
    production_settings::RunSettings,
    quality_facts::{INSPECTION, REWORK_COMPLETED, REWORK_STARTED},
    scenario::{Rejection, reject},
    simulation::{INSPECTION_COMPLETED_EVENT, OperationCompletion},
};

const MAX_WINDOW: u64 = 7 * 1440;
pub(crate) const OVERVIEW: &str = "read_quality_overview";
pub(crate) const COHORT: &str = "read_quality_cohort";
pub(crate) const OBSERVATION: &str = "read_quality_observation";
pub(crate) const QUEUE: &str = "read_quality_disposition_queue";
pub(crate) const BATCH: &str = "read_batch_impact";
pub(crate) const TOOLS: [&str; 5] = [OVERVIEW, COHORT, OBSERVATION, QUEUE, BATCH];
pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS quality_analysis_facts (
        run TEXT NOT NULL, kind TEXT NOT NULL, subject TEXT NOT NULL,
        cursor INTEGER NOT NULL, minute INTEGER NOT NULL, detail TEXT,
        PRIMARY KEY(run,kind,subject,cursor)
    );";

pub(crate) fn is_read(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub(crate) fn spec(name: &str) -> Spec {
    let (name, description, mut fields, required) = match name {
        COHORT | OVERVIEW => (
            if name == COHORT { COHORT } else { OVERVIEW },
            "Read first inspection and final disposition by operation, equipment and period",
            json!({"from_minute":{"type":"integer","minimum":0,"maximum":i64::MAX},
                "to_minute":{"type":"integer","minimum":1,"maximum":i64::MAX},
                "operation":text(),"equipment_id":text()}),
            vec![],
        ),
        OBSERVATION => (
            OBSERVATION,
            "Read inspection and disposition evidence for a work order",
            json!({"work_order":text()}),
            vec!["work_order"],
        ),
        QUEUE => (
            QUEUE,
            "Read outstanding quality dispositions and blocked work orders",
            json!({}),
            vec![],
        ),
        _ => (
            BATCH,
            "Read a material lot's holds and linked work orders",
            json!({"lot_id":text()}),
            vec![],
        ),
    };
    fields["offset"] = json!({"type":"integer","minimum":0,"maximum":i64::MAX});
    fields["limit"] = crate::world::limit_schema(crate::world::MANAGER_LIMIT_MAX);
    Spec {
        name,
        description,
        domain: "quality",
        effect: "read",
        input: object(&required, fields),
        output: json!({"type":"object"}),
        preconditions: &["production_site_run"],
        side_effect: "none",
        errors: &[
            "RUN_NOT_FOUND",
            "INVALID_ARGUMENT",
            "QUALITY_ANALYSIS_UNAVAILABLE",
        ],
        visibility: "run",
    }
}

/// Additional immutable timing and relationship evidence. Business records remain authoritative.
pub(crate) fn record(
    tx: &Transaction<'_>,
    run: &str,
    kind: &str,
    subject: &str,
    cursor: i64,
    minute: u64,
    detail: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO quality_analysis_facts VALUES (?1,?2,?3,?4,?5,?6)",
        params![run, kind, subject, cursor, minute as i64, detail],
    )?;
    Ok(())
}

#[derive(Serialize)]
struct Observation {
    work_order: String,
    inspection_id: Option<String>,
    operation: Option<String>,
    equipment_id: Option<String>,
    work_center: Option<String>,
    stage: String,
    quantity: Option<usize>,
    first_result: Option<String>,
    first_minute: Option<u64>,
    final_result: Option<String>,
    final_minute: Option<u64>,
    failed_characteristics: Vec<String>,
    reinspections: Vec<Value>,
    open_status: Option<String>,
}

impl Observation {
    fn blank(order: String, stage: impl Into<String>) -> Self {
        Self {
            work_order: order,
            stage: stage.into(),
            inspection_id: None,
            operation: None,
            equipment_id: None,
            work_center: None,
            quantity: None,
            first_result: None,
            first_minute: None,
            final_result: None,
            final_minute: None,
            failed_characteristics: vec![],
            reinspections: vec![],
            open_status: None,
        }
    }
}

#[derive(Default)]
struct Counts {
    observations: usize,
    quantity_in_scope: usize,
    first_known: usize,
    first_passed: usize,
    closed_known: usize,
    closed_passed: usize,
    scrapped: usize,
    unknown_quantity_observations: usize,
    failed_characteristics: BTreeMap<String, usize>,
    failed_without_characteristics: usize,
    failed_inspections: usize,
}

impl Counts {
    fn add(&mut self, row: &Observation, first: bool, final_result: bool) {
        self.observations += 1;
        if row.quantity.is_none() {
            self.unknown_quantity_observations += 1;
        }
        let quantity = row.quantity.unwrap_or(0);
        self.quantity_in_scope += quantity;
        if first && let Some(result) = row.first_result.as_deref() {
            self.first_known += quantity;
            self.first_passed += if result == "pass" { quantity } else { 0 };
            if result == "fail" {
                self.failed_inspections += 1;
                if row.failed_characteristics.is_empty() {
                    self.failed_without_characteristics += 1;
                }
                for characteristic in &row.failed_characteristics {
                    *self
                        .failed_characteristics
                        .entry(characteristic.clone())
                        .or_default() += 1;
                }
            }
        }
        if final_result && let Some(result) = row.final_result.as_deref() {
            self.closed_known += quantity;
            self.closed_passed += if result == "pass" { quantity } else { 0 };
            self.scrapped += if result == "scrap" { quantity } else { 0 };
        }
    }

    fn value(&self) -> Value {
        let ratio = |a: usize, b: usize| (b > 0).then(|| a as f64 / b as f64);
        json!({
            "observations":self.observations,
            "quantity_with_evidence":self.quantity_in_scope,
            "unknown_quantity_observations":self.unknown_quantity_observations,
            "first_passed_quantity":self.first_passed,"first_known_quantity":self.first_known,
            "first_missing_quantity":self.quantity_in_scope - self.first_known,
            "first_pass_yield":ratio(self.first_passed,self.first_known),
            "first_result_coverage":ratio(self.first_known,self.quantity_in_scope),
            "closed_passed_quantity":self.closed_passed,"closed_known_quantity":self.closed_known,
            "final_yield":ratio(self.closed_passed,self.closed_known),
            "scrapped_quantity":self.scrapped,
            "failed_inspections":self.failed_inspections,
            "failed_without_characteristics":self.failed_without_characteristics,
            "failed_characteristics":self.failed_characteristics
        })
    }
}

#[derive(Default)]
struct AutomaticQuality<'a> {
    first: BTreeMap<&'a str, &'a Event>,
    reinspections: BTreeMap<&'a str, Vec<&'a Event>>,
    starts: BTreeMap<&'a str, &'a Event>,
    completions: BTreeMap<&'a str, &'a Event>,
}

impl<'a> AutomaticQuality<'a> {
    fn from_events(events: &'a [Event]) -> Self {
        let mut quality = Self::default();
        for event in events {
            let payload = &event.payload;
            match event.kind.as_str() {
                INSPECTION if payload["stage"] == "first" => {
                    if let Some(order) = payload["work_order"].as_str() {
                        quality.first.entry(order).or_insert(event);
                    }
                }
                INSPECTION if payload["stage"] == "reinspection" => {
                    if let Some(first) = payload["reinspection_of"].as_str() {
                        quality.reinspections.entry(first).or_default().push(event);
                    }
                }
                REWORK_STARTED | REWORK_COMPLETED => {
                    if let Some(first) = payload["first_inspection_id"].as_str() {
                        let records = if event.kind == REWORK_STARTED {
                            &mut quality.starts
                        } else {
                            &mut quality.completions
                        };
                        records.entry(first).or_insert(event);
                    }
                }
                _ => {}
            }
        }
        quality
    }

    fn apply(&self, observation: &mut Observation) -> anyhow::Result<()> {
        let Some(first) = self.first.get(observation.work_order.as_str()) else {
            return Ok(());
        };
        let id = first.payload["inspection_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing inspection reference"))?;
        observation.inspection_id = Some(id.into());
        observation.failed_characteristics = failed_characteristics(first)?;
        if let Some(events) = self.reinspections.get(id) {
            for event in events {
                observation.reinspections.push(json!({
                    "inspection_id":event.payload["inspection_id"],
                    "status":if event.payload["result"] == "pass" { "passed" } else { "failed" },
                    "minute":event.minute,"failed_characteristics":failed_characteristics(event)?
                }));
            }
        }
        if let Some(end) = self.completions.get(id) {
            observation.final_minute = Some(end.minute);
            observation.final_result = end.payload["disposition"].as_str().map(str::to_owned);
            observation.open_status = None;
        } else if self.starts.contains_key(id) && observation.final_result.is_none() {
            observation.open_status = Some("awaiting_reinspection".into());
        }
        Ok(())
    }
}

fn failed_characteristics(event: &Event) -> anyhow::Result<Vec<String>> {
    let value = &event.payload["failed_characteristics"];
    if value.is_null() {
        return Ok(vec![]);
    }
    Ok(serde_json::from_value(value.clone())?)
}

#[derive(Default)]
struct ReworkCounts<'a> {
    occupation_minutes: u64,
    pieces_by_order: BTreeMap<&'a str, u64>,
    attempts: usize,
    pending: usize,
    passed: usize,
    failed: usize,
    scrapped: usize,
}

impl<'a> ReworkCounts<'a> {
    fn add_start(&mut self, order: &'a str, quantity: u64) {
        self.attempts += 1;
        self.pieces_by_order.entry(order).or_insert(quantity);
    }

    fn add_completion(&mut self, end: &Event) {
        match end.payload["disposition"].as_str() {
            Some("pass") => self.passed += 1,
            Some("scrap") => {
                self.failed += 1;
                self.scrapped += 1;
            }
            Some("fail") => self.failed += 1,
            _ => {}
        }
    }

    fn value(&self, available: bool) -> Value {
        if !available {
            return json!({"occupation_minutes":null,"quantity":null,"attempts":null,
                "outcomes":null,"coverage":"REWORK_FACTS_UNAVAILABLE"});
        }
        json!({"occupation_minutes":self.occupation_minutes,
            "quantity":self.pieces_by_order.values().sum::<u64>(),"attempts":self.attempts,
            "outcomes":{"passed":self.passed,"failed":self.failed,"scrapped":self.scrapped,"pending":self.pending},
            "coverage":"AUTOMATIC_FINAL_INSPECTION"})
    }
}

type QualityGroup<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    String,
    Option<String>,
);

type FactKey = (String, String);

#[derive(Default)]
struct Facts {
    records: BTreeMap<FactKey, (u64, Option<String>)>,
    denied: Vec<(u64, String)>,
}

impl Facts {
    fn load(tx: &Transaction<'_>, run: &str) -> anyhow::Result<Self> {
        let mut statement = tx.prepare(
            "SELECT kind,subject,minute,detail FROM quality_analysis_facts
             WHERE run=?1 ORDER BY cursor,kind,subject",
        )?;
        let mut facts = Self::default();
        let mut rows = statement.query([run])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let subject: String = row.get(1)?;
            let minute = u64::try_from(row.get::<_, i64>(2)?)?;
            let detail: Option<String> = row.get(3)?;
            if kind == "gate_denied" {
                if let Some(order) = detail {
                    facts.denied.push((minute, order));
                }
            } else {
                facts.records.insert((kind, subject), (minute, detail));
            }
        }
        Ok(facts)
    }

    fn get(&self, kind: &str, subject: &str) -> Option<&(u64, Option<String>)> {
        self.records.get(&(kind.into(), subject.into()))
    }
}

pub(crate) struct Run<'a> {
    pub id: &'a str,
    pub settings: &'a RunSettings,
    pub events: &'a [Event],
    pub clock: u64,
    pub cursor: i64,
    pub machining_inspections: bool,
    pub automatic_rework: bool,
}

impl Run<'_> {
    fn observations(
        &self,
        tx: &Transaction<'_>,
        facts: &Facts,
        automatic: &AutomaticQuality,
    ) -> anyhow::Result<Vec<Observation>> {
        let mut out = Vec::new();
        let mut automatic_orders = BTreeSet::new();
        for event in self
            .events
            .iter()
            .filter(|event| event.kind == INSPECTION_COMPLETED_EVENT)
        {
            let Some(completions) = event.payload.get("completions") else {
                continue;
            };
            for completion in
                serde_json::from_value::<Vec<OperationCompletion>>(completions.clone())?
            {
                let id = completion.work_order;
                if !automatic_orders.insert(id.clone()) {
                    continue;
                }
                let mut item = Observation::blank(id, "final_inspection");
                item.first_result = completion.result;
                item.first_minute = Some(event.minute);
                item.quantity = Some(completion.quantity);
                item.operation = Some("inspection".into());
                item.equipment_id = Some(completion.device);
                item.work_center = Some(completion.work_center);
                if completion.lot_id.is_some() && item.first_result.as_deref() == Some("pass") {
                    item.final_result = Some("pass".into());
                    item.final_minute = Some(event.minute);
                } else if let Some((minute, disposition)) =
                    facts.get("disposition", &item.work_order)
                {
                    item.final_result = disposition.clone();
                    item.final_minute = Some(*minute);
                } else if item.first_result.as_deref() == Some("fail") {
                    item.open_status = Some("awaiting_disposition".into());
                }
                automatic.apply(&mut item)?;
                out.push(item);
            }
        }

        for (order, (minute, result)) in
            facts.records.iter().filter_map(|((kind, order), entry)| {
                (kind == "terminal_inspection" && !automatic_orders.contains(order))
                    .then_some((order, entry))
            })
        {
            let mut item = Observation::blank(order.clone(), "final_inspection");
            item.operation = Some("inspection".into());
            item.first_minute = Some(*minute);
            item.first_result = result.clone();
            if let Some((minute, result)) = facts.get("disposition", order) {
                item.final_minute = Some(*minute);
                item.final_result = result.clone();
            } else if item.first_result.as_deref() == Some("pass") {
                item.final_minute = Some(*minute);
                item.final_result = Some("pass".into());
            } else {
                item.open_status = Some("awaiting_disposition".into());
            }
            out.push(item);
        }
        for ((kind, order), (minute, result)) in &facts.records {
            if kind == "disposition"
                && !automatic_orders.contains(order)
                && facts.get("terminal_inspection", order).is_none()
            {
                let mut item = Observation::blank(order.clone(), "final_inspection");
                item.operation = Some("inspection".into());
                item.final_minute = Some(*minute);
                item.final_result = result.clone();
                out.push(item);
            }
        }
        self.inspection_orders(tx, facts, &mut out)?;
        Ok(out)
    }

    fn inspection_orders(
        &self,
        tx: &Transaction<'_>,
        facts: &Facts,
        out: &mut Vec<Observation>,
    ) -> anyhow::Result<()> {
        let mut statement = tx.prepare(
            "SELECT i.id,i.work_order,m.kind,r.status,n.state,s.receipt,
                (SELECT json_group_array(characteristic) FROM (
                    SELECT characteristic FROM quality_measurements q
                    WHERE q.run=i.run AND q.inspection=i.id AND q.passed=0 ORDER BY characteristic)),
                m.report
             FROM quality_inspections i
             LEFT JOIN quality_machining_inspections m ON m.run=i.run AND m.inspection=i.id
             LEFT JOIN quality_inspection_results r ON r.run=i.run AND r.inspection=i.id
             LEFT JOIN quality_nonconformances n ON n.run=i.run AND n.inspection=i.id
             LEFT JOIN stock_receipt_inspections s ON s.run=i.run AND s.inspection=i.id
             LEFT JOIN quality_analysis_facts df ON df.run=i.run AND df.subject=i.id
                AND df.kind='inspection_completed'
             WHERE i.run=?1 ORDER BY r.status IS NULL,coalesce(df.cursor,0),i.id",
        )?;
        let mut rows = statement.query([self.id])?;
        let mut reinspections = BTreeMap::<String, Vec<Value>>::new();
        let mut report_roots = BTreeMap::<String, String>::new();
        let event_assets: BTreeMap<_, _> = self
            .events
            .iter()
            .filter(|event| event.kind == crate::quality_facts::FIRST_ARTICLE_FAILED)
            .filter_map(|event| Some((event.payload["inspection_id"].as_str()?, &event.payload)))
            .collect();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let kind: Option<String> = row.get(2)?;
            let report: Option<String> = row.get(7)?;
            let explicit_parent = facts
                .get("inspection_created", &id)
                .and_then(|(_, parent)| parent.as_ref());
            let previous_report_check = report.as_ref().and_then(|report| report_roots.get(report));
            if let Some(original) = explicit_parent.or(previous_report_check) {
                let status: Option<String> = row.get(3)?;
                let minute = facts.get("inspection_completed", &id).map(|fact| fact.0);
                let characteristics: Vec<String> = serde_json::from_str(&row.get::<_, String>(6)?)?;
                reinspections
                    .entry(original.clone())
                    .or_default()
                    .push(json!({
                        "inspection_id":id,"status":status.unwrap_or_else(|| "pending".into()),
                        "minute":minute,"failed_characteristics":characteristics
                    }));
                continue;
            }
            if let Some(report) = report {
                report_roots.insert(report, id.clone());
            }
            let receiving: Option<String> = row.get(5)?;
            let status: Option<String> = row.get(3)?;
            let state: Option<String> = row.get(4)?;
            let state: Value = state
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or(Value::Null);
            let mut item = Observation::blank(
                row.get(1)?,
                kind.as_deref().unwrap_or(if receiving.is_some() {
                    "receiving"
                } else {
                    "inspection"
                }),
            );
            item.inspection_id = Some(id.clone());
            if kind.is_some() {
                item.operation = Some("machining".into());
                if kind.as_deref() == Some("first_article") {
                    item.quantity = Some(1);
                }
            }
            if let Some(payload) = event_assets.get(id.as_str()) {
                item.equipment_id = payload["equipment_id"].as_str().map(str::to_owned);
            }
            if let Some((minute, detail)) = facts.get("inspection_completed", &id) {
                item.first_minute = Some(*minute);
                if let Some(context) = detail {
                    let context: Value = serde_json::from_str(context)?;
                    item.work_center = context["work_center"].as_str().map(str::to_owned);
                    item.equipment_id = context["equipment_id"].as_str().map(str::to_owned);
                }
            }
            item.first_result = match status.as_deref() {
                Some("passed") => Some("pass".into()),
                Some("failed") => Some("fail".into()),
                _ => None,
            };
            item.failed_characteristics = serde_json::from_str(&row.get::<_, String>(6)?)?;
            if status.as_deref() == Some("passed") && receiving.is_none() {
                item.final_result = Some("pass".into());
                item.final_minute = item.first_minute;
            } else if let Some(receipt) = &receiving
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM stock_receipt_releases WHERE run=?1 AND receipt=?2)",
                    params![self.id,receipt], |row| row.get::<_,bool>(0),
                )?
            {
                // The release can include accepted and rejected quantities. The
                // inspection outcome alone cannot supply a closed quantity.
            } else if state["status"] == "released" {
                item.final_result = Some(
                    if state["history"][2]["decision"] == "scrap" {
                        "scrap"
                    } else {
                        "pass"
                    }
                    .into(),
                );
                item.final_minute = facts.get("quality_released", &id).map(|fact| fact.0);
            } else {
                item.open_status = Some(
                    match state["status"].as_str() {
                        Some("disposed") => "awaiting_release",
                        Some("held") => "held",
                        _ if status.as_deref() == Some("failed") => "awaiting_disposition",
                        _ => "awaiting_inspection",
                    }
                    .into(),
                );
            }
            out.push(item);
        }
        for row in out.iter_mut() {
            if let Some(id) = &row.inspection_id {
                if let Some(children) = reinspections.remove(id) {
                    row.reinspections.extend(children);
                }
                let mut index = 0;
                while let Some(child) = row.reinspections.get(index) {
                    if let Some(child_id) = child["inspection_id"].as_str()
                        && let Some(children) = reinspections.remove(child_id)
                    {
                        row.reinspections.extend(children);
                    }
                    index += 1;
                }
                if row.open_status.is_some()
                    && row
                        .reinspections
                        .iter()
                        .any(|row| row["status"] == "pending")
                {
                    row.open_status = Some("awaiting_reinspection".into());
                }
            }
        }
        Ok(())
    }

    fn period(
        &self,
        center: Option<&str>,
        minute: u64,
    ) -> anyhow::Result<(String, Option<String>)> {
        let day = self.settings.quality_day(minute)?;
        let shift = center
            .map(|center| self.settings.work_center_shift(center, minute))
            .transpose()?
            .flatten()
            .and_then(|row| row.shift_id)
            .map(str::to_owned);
        Ok((day, shift))
    }

    fn summarize_rework<'a>(
        &self,
        automatic: &AutomaticQuality<'a>,
        args: &Map<String, Value>,
        window: std::ops::Range<u64>,
        groups: &mut BTreeMap<QualityGroup<'a>, (Counts, ReworkCounts<'a>)>,
    ) -> anyhow::Result<ReworkCounts<'a>> {
        let mut total = ReworkCounts::default();
        for (id, start) in &automatic.starts {
            let payload = &start.payload;
            let operation = payload["operation"].as_str();
            let equipment = payload["equipment_id"].as_str();
            if !matches_filters(args, operation, equipment) {
                continue;
            }
            let order = payload["work_order"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing rework work order"))?;
            let quantity = payload["quantity"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("missing rework quantity"))?;
            let center = payload["work_center_id"].as_str();
            let group = |minute| -> anyhow::Result<_> {
                let (day, shift) = self.period(center, minute)?;
                Ok(("final_inspection", operation, equipment, day, shift))
            };
            let end = automatic.completions.get(id).copied();
            if window.contains(&start.minute) {
                let counts = &mut groups.entry(group(start.minute)?).or_default().1;
                counts.add_start(order, quantity);
                total.add_start(order, quantity);
                if end.is_none_or(|end| end.minute >= window.end) {
                    total.pending += 1;
                    counts.pending += 1;
                }
            }
            if let Some(end) = end.filter(|end| window.contains(&end.minute)) {
                total.add_completion(end);
                groups
                    .entry(group(end.minute)?)
                    .or_default()
                    .1
                    .add_completion(end);
            }

            // The station remains assigned through reinspection, including off-shift minutes.
            let occupied_until = end.map_or(self.clock, |end| end.minute).min(window.end);
            let occupied_from = start.minute.max(window.start);
            total.occupation_minutes += occupied_until.saturating_sub(occupied_from);
            for minute in occupied_from..occupied_until {
                groups
                    .entry(group(minute)?)
                    .or_default()
                    .1
                    .occupation_minutes += 1;
            }
        }
        Ok(total)
    }

    /// The requested half-open window. Without a start it covers the longest span a read
    /// may ask for, so a short run is read from its first minute.
    fn window(&self, args: &Map<String, Value>) -> (u64, u64) {
        let minute = |name| args.get(name).and_then(Value::as_u64);
        let to = minute("to_minute").unwrap_or(self.clock + 1);
        let from = minute("from_minute")
            .unwrap_or_else(|| crate::equipment_analysis::recent_from(to, MAX_WINDOW));
        (from, to)
    }

    fn summary(
        &self,
        rows: &[Observation],
        args: &Map<String, Value>,
        facts: &Facts,
        automatic: &AutomaticQuality,
    ) -> anyhow::Result<Value> {
        let (from, to) = self.window(args);
        let in_window = |minute: u64| (from..to).contains(&minute);
        let mut all = Counts::default();
        let mut groups = BTreeMap::<QualityGroup, (Counts, ReworkCounts)>::new();
        let mut by_stage = BTreeMap::<&str, Counts>::new();
        let mut undated = 0;
        for row in rows {
            if !matches_filters(args, row.operation.as_deref(), row.equipment_id.as_deref()) {
                continue;
            }
            let first = row.first_minute.is_some_and(in_window);
            let final_result = row.final_minute.is_some_and(in_window);
            if (row.first_result.is_some() && row.first_minute.is_none())
                || (row.final_result.is_some() && row.final_minute.is_none())
            {
                undated += 1;
            }
            if !first && !final_result {
                continue;
            }
            if row.stage == "final_inspection"
                || args.contains_key("operation")
                || args.contains_key("equipment_id")
            {
                all.add(row, first, final_result);
            }
            by_stage
                .entry(&row.stage)
                .or_default()
                .add(row, first, final_result);
            // Use the first inspection period only for its own result. A later close
            // contributes to its actual period, even across a shift boundary.
            let mut period_rows = BTreeMap::<_, (bool, bool)>::new();
            for (first_lane, minute) in [
                (true, row.first_minute.filter(|_| first)),
                (false, row.final_minute.filter(|_| final_result)),
            ] {
                if let Some(minute) = minute {
                    let period = self.period(row.work_center.as_deref(), minute)?;
                    let lanes = period_rows.entry(period).or_default();
                    if first_lane {
                        lanes.0 = true;
                    } else {
                        lanes.1 = true;
                    }
                }
            }
            for ((day, shift), (first, final_result)) in period_rows {
                groups
                    .entry((
                        row.stage.as_str(),
                        row.operation.as_deref(),
                        row.equipment_id.as_deref(),
                        day,
                        shift,
                    ))
                    .or_default()
                    .0
                    .add(row, first, final_result);
            }
        }
        let rework = self.summarize_rework(automatic, args, from..to, &mut groups)?;
        let (items, next_offset) = page(groups.into_iter().map(|((stage, operation, equipment, day, shift), (counts, rework))| {
            json!({"stage":stage,"operation":operation,"equipment_id":equipment,"local_date":day,"shift_id":shift,
                "quality":counts.value(),"rework":rework.value(self.automatic_rework && stage == "final_inspection")})
        }), args);
        Ok(
            json!({"from_minute":from,"to_minute":to,"quality":all.value(),
            "items":items,"next_offset":next_offset,"undated_observations":undated,
            "by_stage":by_stage.into_iter().map(|(stage,counts)| (stage,counts.value())).collect::<BTreeMap<_,_>>(),
            "gate_denial_count":self.machining_inspections.then(|| facts.denied.iter().filter(|(minute,_)| in_window(*minute)).count()),
            "rework":rework.value(self.automatic_rework && args.get("operation").is_none_or(|value| value == "inspection"))}),
        )
    }

    pub fn read(
        &self,
        tx: &Transaction<'_>,
        name: &str,
        args: &Map<String, Value>,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        if matches!(name, OVERVIEW | COHORT) {
            let (from, to) = self.window(args);
            if from >= to || to > self.clock + 1 || to - from > MAX_WINDOW {
                return Ok(Err(reject("INVALID_ARGUMENT", "to_minute")));
            }
        }
        let facts = Facts::load(tx, self.id)?;
        let mut response = if name == BATCH {
            batch_impact(tx, self.id, args, &facts)?
        } else {
            let automatic = AutomaticQuality::from_events(self.events);
            let rows = self.observations(tx, &facts, &automatic)?;
            match name {
                OVERVIEW | COHORT => {
                    let mut summary = self.summary(&rows, args, &facts, &automatic)?;
                    if name == OVERVIEW {
                        let queue: Vec<_> = rows
                            .iter()
                            .filter(|row| row.open_status.is_some())
                            .collect();
                        let orders: BTreeSet<_> = queue.iter().map(|row| &row.work_order).collect();
                        summary["outstanding_checks"] = queue.len().into();
                        summary["outstanding_orders"] = orders.len().into();
                        summary["isolated_lots"] = tx
                            .query_row(
                                "SELECT count(*) FROM stock_effective_lot_holds WHERE run=?1",
                                [self.id],
                                |row| row.get::<_, i64>(0),
                            )?
                            .into();
                    }
                    summary
                }
                OBSERVATION => {
                    let (items, next) = page(
                        rows.iter()
                            .filter(|row| {
                                Some(row.work_order.as_str()) == args["work_order"].as_str()
                            })
                            .map(|row| json!(row)),
                        args,
                    );
                    json!({"items":items,"next_offset":next})
                }
                _ => {
                    let (items, next) = page(
                        rows.iter()
                            .filter(|row| row.open_status.is_some())
                            .map(|row| {
                                let mut entry = json!(row);
                                let since = row.first_minute.or_else(|| {
                                    row.inspection_id
                                        .as_deref()
                                        .and_then(|id| facts.get("inspection_created", id))
                                        .map(|fact| fact.0)
                                });
                                entry["age_minutes"] =
                                    json!(since.map(|start| self.clock.saturating_sub(start)));
                                entry["blocks_work_order"] = json!(
                                    row.first_result.as_deref() == Some("fail")
                                        && row.stage != "receiving"
                                );
                                entry["first_article_not_recovered"] = json!(
                                    row.stage == "first_article"
                                        && row.first_result.as_deref() == Some("fail")
                                );
                                json!(entry)
                            }),
                        args,
                    );
                    json!({"items":items,"next_offset":next})
                }
            }
        };
        response["ok"] = true.into();
        response["run_id"] = self.id.into();
        response["site_id"] = self.settings.site().into();
        response["committed_minute"] = self.clock.into();
        response["event_cursor"] = self.events.len().into();
        response["business_cursor"] = self.cursor.into();
        Ok(Ok(response))
    }
}

fn matches_filters(
    args: &Map<String, Value>,
    operation: Option<&str>,
    equipment: Option<&str>,
) -> bool {
    args.get("operation")
        .is_none_or(|value| value.as_str() == operation)
        && args
            .get("equipment_id")
            .is_none_or(|value| value.as_str() == equipment)
}

fn page<T>(items: impl Iterator<Item = T>, args: &Map<String, Value>) -> (Vec<T>, Option<usize>) {
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
    let mut items = items.skip(offset).take(limit + 1).collect::<Vec<_>>();
    let next = (items.len() > limit).then(|| {
        items.pop();
        offset + limit
    });
    (items, next)
}

fn batch_impact(
    tx: &Transaction<'_>,
    run: &str,
    args: &Map<String, Value>,
    facts: &Facts,
) -> anyhow::Result<Value> {
    let selected = args.get("lot_id").and_then(Value::as_str);
    let mut query = tx.prepare(
        "SELECT hold,lot,held_cursor,released_cursor FROM stock_quality_holds WHERE run=?1
         UNION ALL
         SELECT NULL,batch,NULL,NULL FROM scenario_holds WHERE run=?1
         ORDER BY lot,held_cursor",
    )?;
    let mut holds = query
        .query_map([run], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(lot) = selected
        && !holds.iter().any(|(_, existing, _, _)| existing == lot)
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM stock_available_lots WHERE run=?1 AND lot=?2)",
            params![run, lot],
            |row| row.get::<_, bool>(0),
        )?
    {
        holds.push((None, lot.to_owned(), None, None));
    }
    let (holds, next) = page(
        holds
            .into_iter()
            .filter(|(_, lot, _, _)| selected.is_none_or(|selected| selected == lot)),
        args,
    );
    let mut rows = Vec::with_capacity(holds.len());
    let legacy_uses = crate::mes::quality_lot_uses(tx, run)?;
    for (hold, lot, held_cursor, released_cursor) in holds {
        let (affected, unaffected) = linked_orders(tx, run, &lot, &legacy_uses)?;
        let batch_state = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM stock_effective_lot_holds WHERE run=?1 AND batch=?2)",
            params![run, &lot],
            |row| row.get::<_, bool>(0),
        )?;
        let item: Option<(String,String)> = tx.query_row(
            "SELECT item,unit FROM stock_available_lots WHERE run=?1 AND lot=?2 AND posted_cursor IS NOT NULL",
            params![run,&lot], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        let inventory = item
            .map(|(item, unit)| {
                let (on_hand, pending, reserved, held) =
                    crate::inventory::balance(tx, run, &item, None, None, Some(&lot))?;
                let available = if batch_state {
                    0
                } else {
                    (on_hand - pending - reserved - held).max(0)
                };
                Ok::<_, rusqlite::Error>(json!({"item_id":item,"unit":unit,
                "on_hand":crate::inventory::quantity(on_hand),
                "available":crate::inventory::quantity(available)}))
            })
            .transpose()?;
        rows.push(json!({"lot_id":lot,"hold_id":hold,"held":batch_state,
            "hold_active":hold.as_ref().map(|_| released_cursor.is_none()),
            "held_cursor":held_cursor,"released_cursor":released_cursor,
            "held_minute":hold.as_deref().and_then(|id| facts.get("lot_held",id)).map(|fact| fact.0),
            "released_minute":hold.as_deref().and_then(|id| facts.get("lot_released",id)).map(|fact| fact.0),
            "inventory":inventory,"affected_work_orders":affected,"unaffected_work_orders":unaffected}));
    }
    Ok(json!({"items":rows,"next_offset":next}))
}

fn linked_orders(
    tx: &Transaction<'_>,
    run: &str,
    lot: &str,
    legacy_uses: &BTreeMap<String, BTreeSet<String>>,
) -> anyhow::Result<(BTreeSet<String>, BTreeSet<String>)> {
    // Follow split lots and issued quantities through finished-output lot origins.
    // UNION deduplicates links before recursion, including circular input data.
    let mut statement = tx.prepare(
        "WITH RECURSIVE
           uses(lot,work_order) AS (
             SELECT r.lot,r.work_order FROM stock_reservations r
             LEFT JOIN stock_effective_return_totals t ON t.run=r.run AND t.reservation=r.reservation
             WHERE r.run=?1 AND (r.status IN ('reserved','picked') OR
                 (r.status='issued' AND r.quantity>coalesce(t.quantity,0)))
           ),
           scope(lot) AS (
             SELECT ?2 UNION
             SELECT o.lot FROM stock_available_lots o JOIN scope h ON h.lot=o.parent_lot WHERE o.run=?1 UNION
             SELECT o.lot FROM scope h JOIN uses u ON u.lot=h.lot
             JOIN stock_operation_issues issue ON issue.run=?1
             JOIN stock_reservations r ON r.run=issue.run AND r.reservation=issue.reservation
                 AND r.lot=u.lot AND r.work_order=u.work_order AND r.status='issued'
             JOIN stock_work_order_output w ON w.run=r.run AND w.work_order=r.work_order
             JOIN stock_available_lots o ON o.run=w.run AND o.receipt=w.receipt
           ),
           peers(lot) AS (
             SELECT b.lot FROM stock_available_lots a JOIN stock_available_lots b
             ON b.run=a.run AND b.item=a.item WHERE a.run=?1 AND a.lot=?2
           )
         SELECT DISTINCT work_order,1 FROM uses WHERE lot IN scope
         UNION
         SELECT DISTINCT work_order,0 FROM uses
         WHERE lot IN peers AND lot NOT IN scope AND NOT EXISTS (
             SELECT 1 FROM stock_effective_lot_holds h WHERE h.run=?1 AND h.batch=uses.lot)",
    )?;
    let mut rows = statement.query(params![run, lot])?;
    let mut affected = legacy_uses.get(lot).cloned().unwrap_or_default();
    let mut unaffected = BTreeSet::new();
    while let Some(row) = rows.next()? {
        if row.get::<_, bool>(1)? {
            affected.insert(row.get(0)?);
        } else {
            unaffected.insert(row.get(0)?);
        }
    }
    unaffected.retain(|order| !affected.contains(order));
    Ok((affected, unaffected))
}

pub(crate) fn record_gate_denial(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    cursor: i64,
    minute: u64,
    key: &str,
) -> rusqlite::Result<bool> {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(key)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(tx.execute(
        "INSERT INTO quality_analysis_facts
         SELECT ?1,'gate_denied',?2,?3,?4,?5
         WHERE NOT EXISTS(SELECT 1 FROM quality_analysis_facts
             WHERE run=?1 AND kind='gate_denied' AND subject=?2)
         AND EXISTS(SELECT 1 FROM quality_inspections i
             JOIN quality_machining_inspections m ON m.run=i.run AND m.inspection=i.id
             JOIN quality_inspection_results r ON r.run=i.run AND r.inspection=i.id
             LEFT JOIN quality_nonconformances n ON n.run=i.run AND n.inspection=i.id
             WHERE i.run=?1 AND i.work_order=?5 AND m.kind='first_article' AND r.status='failed'
                AND coalesce(json_extract(n.state,'$.status'),'open') <> 'released')",
        params![run, digest, cursor, minute as i64, order],
    )? > 0)
}
