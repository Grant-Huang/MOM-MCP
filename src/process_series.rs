//! Bounded process series, alarm intervals and inspection association.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    equipment_facts::{CHANGEOVER_COMPLETED, CHANGEOVER_STARTED},
    process_sampling::Config,
    quality_facts::INSPECTION,
    simulation::MACHINING_COMPLETED_EVENT,
};

pub(crate) use mom_mcp::mes_world::{
    PROCESS_SERIES as OPERATION, PROCESS_SERIES_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::PROCESS_SERIES_LABEL;
const PAGE_LIMIT: u64 = 50;
pub(crate) const MAX_WINDOW: u64 = 1440;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub point_id: Option<String>,
    pub equipment_id: Option<String>,
    pub work_order: Option<String>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
}

#[derive(Clone)]
pub(crate) struct Bucket {
    pub point_id: String,
    pub minute: u64,
    pub value: Option<f64>,
    pub quality: String,
    pub peak: Option<f64>,
}

#[derive(Clone)]
pub(crate) struct Alarm {
    pub point_id: String,
    pub minute: u64,
    pub kind: String,
}

#[derive(Clone)]
struct Inspection {
    minute: u64,
    work_order: String,
    equipment_id: Option<String>,
    machining_minute: Option<u64>,
    passed: Option<bool>,
    spec_revision: Option<u64>,
}

impl Inspection {
    fn align_minute(&self) -> u64 {
        self.machining_minute.unwrap_or(self.minute)
    }
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn machining_for(
    events: &[Event],
    work_order: &str,
    inspection_minute: u64,
) -> Option<(u64, String)> {
    let mut latest = None;
    for event in events {
        if event.kind != MACHINING_COMPLETED_EVENT || event.minute > inspection_minute {
            continue;
        }
        let Some(completions) = event.payload["completions"].as_array() else {
            continue;
        };
        for completion in completions {
            if text(&completion["work_order"]).as_deref() != Some(work_order) {
                continue;
            }
            let Some(device) = text(&completion["device"]) else {
                continue;
            };
            latest = Some((event.minute, device));
        }
    }
    latest
}

fn inspections_from(events: &[Event]) -> Vec<Inspection> {
    events
        .iter()
        .filter(|event| event.kind == INSPECTION)
        .filter_map(|event| {
            let work_order = text(&event.payload["work_order"])?;
            let machining = machining_for(events, &work_order, event.minute);
            Some(Inspection {
                minute: event.minute,
                work_order,
                equipment_id: machining
                    .as_ref()
                    .map(|(_, device)| device.clone())
                    .or_else(|| text(&event.payload["equipment_id"])),
                machining_minute: machining.map(|(minute, _)| minute),
                passed: event.payload["passed"]
                    .as_bool()
                    .or_else(|| match event.payload["result"].as_str() {
                        Some("pass") => Some(true),
                        Some("fail") => Some(false),
                        _ => None,
                    }),
                spec_revision: event.payload["measurement"]["spec_revision"].as_u64(),
            })
        })
        .collect()
}

fn usable(bucket: &Bucket) -> bool {
    bucket.quality == "good" && bucket.value.is_some()
}

fn collapse(buckets: &[Bucket]) -> Vec<Bucket> {
    let mut ordered = buckets.to_vec();
    ordered.sort_by_key(|bucket| bucket.minute);
    let mut collapsed: Vec<Bucket> = Vec::new();
    for bucket in ordered {
        if let Some(last) = collapsed.last_mut()
            && last.minute == bucket.minute
            && last.point_id == bucket.point_id
        {
            last.peak = match (last.peak, bucket.peak.or(bucket.value)) {
                (Some(left), Some(right)) => Some(left.max(right)),
                (left, right) => left.or(right),
            };
            if usable(&bucket) {
                last.value = bucket.value;
                last.quality = bucket.quality;
            }
            continue;
        }
        collapsed.push(bucket);
    }
    collapsed
}

fn missing_intervals(rows: &[Bucket], from: u64, to: u64, interval: u64) -> Vec<Value> {
    let present: BTreeSet<u64> = rows
        .iter()
        .filter(|row| usable(row))
        .map(|row| row.minute)
        .collect();
    let mut gaps = Vec::new();
    let mut start = None;
    let mut minute = from.max(1).div_ceil(interval) * interval;
    while minute < to {
        if !present.contains(&minute) {
            start.get_or_insert(minute);
        } else if let Some(open) = start.take() {
            gaps.push(json!({"from_minute": open, "to_minute": minute}));
        }
        minute += interval;
    }
    if let Some(open) = start {
        gaps.push(json!({"from_minute": open, "to_minute": to}));
    }
    gaps
}

fn alarm_intervals(
    alarms: &[Alarm],
    point_id: &str,
    from: u64,
    to: u64,
) -> (Vec<Value>, Vec<Value>) {
    let mut records: Vec<_> = alarms
        .iter()
        .filter(|alarm| alarm.point_id == point_id && (from..to).contains(&alarm.minute))
        .cloned()
        .collect();
    records.sort_by_key(|alarm| (alarm.minute, alarm.kind.clone()));
    let raw: Vec<Value> = records
        .iter()
        .map(|alarm| json!({"minute": alarm.minute, "kind": alarm.kind}))
        .collect();
    let mut intervals = Vec::new();
    let mut open = alarms
        .iter()
        .filter(|a| a.point_id == point_id && a.minute < from)
        .max_by_key(|a| a.minute)
        .filter(|a| a.kind == "opened")
        .map(|_| from);
    for alarm in &records {
        if alarm.kind == "opened" && open.is_none() {
            open = Some(alarm.minute);
        } else if alarm.kind == "closed"
            && let Some(started) = open.take()
        {
            intervals.push(json!({
                "from_minute": started,
                "to_minute": alarm.minute,
                "closed": true
            }));
        }
    }
    if let Some(started) = open {
        intervals.push(json!({
            "from_minute": started,
            "to_minute": to,
            "closed": false
        }));
    }
    (intervals, raw)
}

fn orders_in(inspections: &[Inspection], equipment: &str, from: u64, to: u64) -> BTreeSet<String> {
    inspections
        .iter()
        .filter(|row| {
            (from..to).contains(&row.align_minute())
                && row.equipment_id.as_deref() == Some(equipment)
        })
        .map(|row| row.work_order.clone())
        .collect()
}

fn product_segments(events: &[Event], equipment: &str, from: u64, to: u64) -> Vec<Value> {
    let mut changes: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event.kind.as_str(),
                CHANGEOVER_STARTED | CHANGEOVER_COMPLETED
            ) && text(&event.payload["equipment_id"]).as_deref() == Some(equipment)
        })
        .collect();
    if changes.is_empty() {
        return Vec::new();
    }
    changes.sort_by_key(|event| (event.minute, event.cursor));
    let mut part = changes
        .iter()
        .find(|event| event.kind == CHANGEOVER_STARTED)
        .and_then(|event| text(&event.payload["from_part_number"]));
    let mut phase_from = None;
    let mut phase_to = None;
    let mut open_from = from;
    let mut segments = Vec::new();
    let push = |segments: &mut Vec<Value>,
                start: u64,
                end: u64,
                part: &Option<String>,
                phase_from: &Option<String>,
                phase_to: &Option<String>| {
        if start >= end {
            return;
        }
        if phase_from.is_some() {
            segments.push(json!({
                "from_minute": start,
                "to_minute": end,
                "part_number": Value::Null,
                "phase": "changeover",
                "from_part_number": phase_from,
                "to_part_number": phase_to
            }));
        } else if let Some(part) = part {
            segments.push(json!({
                "from_minute": start,
                "to_minute": end,
                "part_number": part
            }));
        }
    };
    for event in changes {
        if event.minute < from {
            if event.kind == CHANGEOVER_STARTED {
                phase_from = text(&event.payload["from_part_number"]);
                phase_to = text(&event.payload["to_part_number"]);
            } else if event.kind == CHANGEOVER_COMPLETED {
                part = text(&event.payload["to_part_number"]).or(part);
                phase_from = None;
                phase_to = None;
            }
            continue;
        }
        if event.minute >= to {
            break;
        }
        push(
            &mut segments,
            open_from,
            event.minute,
            &part,
            &phase_from,
            &phase_to,
        );
        open_from = event.minute;
        if event.kind == CHANGEOVER_STARTED {
            phase_from = text(&event.payload["from_part_number"]);
            phase_to = text(&event.payload["to_part_number"]);
            if part.is_none() {
                part = phase_from.clone();
            }
        } else {
            part = text(&event.payload["to_part_number"]).or(part);
            phase_from = None;
            phase_to = None;
        }
    }
    push(&mut segments, open_from, to, &part, &phase_from, &phase_to);
    segments
}

fn part_at(segments: &[Value], minute: u64) -> Value {
    segments
        .iter()
        .find(|segment| {
            let start = segment["from_minute"].as_u64().unwrap_or(0);
            let end = segment["to_minute"].as_u64().unwrap_or(0);
            (start..end).contains(&minute)
        })
        .map(|segment| segment["part_number"].clone())
        .unwrap_or(Value::Null)
}

fn alarm_open_at(intervals: &[Value], minute: u64) -> bool {
    intervals.iter().any(|interval| {
        let start = interval["from_minute"].as_u64().unwrap_or(0);
        let end = interval["to_minute"].as_u64().unwrap_or(0);
        (start..end).contains(&minute)
    })
}

pub(crate) fn compose(
    config: &Config,
    buckets: &[Bucket],
    alarms: &[Alarm],
    events: &[Event],
    from: u64,
    to: u64,
    selection: &Selection,
) -> Value {
    let point = match selection.point_id.as_deref() {
        Some(id) => config.points.iter().find(|point| point.id == id),
        None if config.points.len() == 1 => config.points.first(),
        None => None,
    };
    let Some(point) = point else {
        return json!({"error":"INVALID_ARGUMENT"});
    };
    if selection
        .equipment_id
        .as_deref()
        .is_some_and(|equipment| equipment != point.equipment_id)
    {
        return json!({"error":"INVALID_ARGUMENT"});
    }
    let rows = collapse(
        &buckets
            .iter()
            .filter(|bucket| bucket.point_id == point.id && (from..to).contains(&bucket.minute))
            .cloned()
            .collect::<Vec<_>>(),
    );
    let inspections = inspections_from(events);
    let scoped: Vec<_> = inspections
        .iter()
        .filter(|row| {
            (from..to).contains(&row.align_minute())
                && row.equipment_id.as_deref() == Some(point.equipment_id.as_str())
                && selection
                    .work_order
                    .as_deref()
                    .is_none_or(|order| order == row.work_order)
        })
        .cloned()
        .collect();
    let limit = selection.limit.unwrap_or(PAGE_LIMIT).min(PAGE_LIMIT) as usize;
    let offset = selection.offset.unwrap_or(0) as usize;
    let page: Vec<Value> = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(|row| {
            json!({
                "minute": row.minute,
                "value": if usable(row) { json!(row.value) } else { Value::Null },
                "peak": row.peak,
                "quality": row.quality,
                "unit": point.unit,
                "interpolated": false
            })
        })
        .collect();
    let next_offset = (offset + page.len() < rows.len()).then_some(offset + page.len());
    let good: Vec<_> = rows.iter().filter(|row| usable(row)).collect();
    let peak = good
        .iter()
        .filter_map(|row| row.peak.or(row.value))
        .reduce(f64::max);
    let over_limit = if good.is_empty() {
        None
    } else {
        Some(
            good.iter()
                .filter(|row| row.value.is_some_and(|value| value >= point.high_limit))
                .count() as u64
                * config.interval_minutes,
        )
    };
    let (intervals, alarm_records) = alarm_intervals(alarms, &point.id, from, to);
    let associations: Vec<Value> = intervals
        .iter()
        .map(|interval| {
            let start = interval["from_minute"].as_u64().unwrap_or(from);
            let end = interval["to_minute"].as_u64().unwrap_or(to);
            let orders = orders_in(&inspections, &point.equipment_id, start, end.max(start + 1));
            let (work_order, basis) = match orders.len() {
                0 => (Value::Null, "no_inspection_in_alarm"),
                1 => (json!(orders.iter().next()), "single_inspection"),
                _ => (Value::Null, "overlapping_work_orders"),
            };
            json!({
                "from_minute": start,
                "to_minute": end,
                "work_order": work_order,
                "match_basis": basis
            })
        })
        .collect();
    let mut specs = Vec::new();
    let mut current: Option<(Option<u64>, u64)> = None;
    for row in &scoped {
        match current {
            Some((revision, _)) if revision == row.spec_revision => {}
            Some((revision, start)) => {
                specs.push(json!({
                    "from_minute": start,
                    "to_minute": row.minute,
                    "spec_revision": revision
                }));
                current = Some((row.spec_revision, row.minute));
            }
            None => current = Some((row.spec_revision, row.minute)),
        }
    }
    if let Some((revision, start)) = current {
        specs.push(json!({
            "from_minute": start,
            "to_minute": to,
            "spec_revision": revision
        }));
    }
    let mut groups = BTreeMap::from([("good", Vec::new()), ("bad", Vec::new())]);
    for inspection in &scoped {
        let key = match inspection.passed {
            Some(true) => "good",
            Some(false) => "bad",
            None => continue,
        };
        if let Some(sample) = rows
            .iter()
            .find(|row| row.minute == inspection.align_minute() && usable(row))
        {
            groups.get_mut(key).unwrap().push(sample.value.unwrap());
        }
    }
    let group_summary = |values: &[f64]| {
        if values.is_empty() {
            Value::Null
        } else {
            json!({
                "count": values.len(),
                "mean": values.iter().sum::<f64>() / values.len() as f64
            })
        }
    };
    let expected = if to > from {
        ((from..to)
            .filter(|minute| *minute > 0 && minute % config.interval_minutes == 0)
            .count()) as u64
    } else {
        0
    };
    let mut gaps = Vec::new();
    if good.is_empty() {
        gaps.push("no_committed_samples");
    }
    if specs.is_empty() {
        gaps.push("no_specification_segment");
    }
    let products = product_segments(events, &point.equipment_id, from, to);
    if products.is_empty() {
        gaps.push("no_product_segment");
    }
    let links: Vec<Value> = scoped
        .iter()
        .take(limit)
        .map(|inspection| {
            let align = inspection.align_minute();
            let sample = rows.iter().find(|row| row.minute == align);
            let raw_value = sample
                .filter(|row| usable(row))
                .and_then(|row| row.value)
                .map_or(Value::Null, |value| json!(value));
            json!({
                "work_order": inspection.work_order,
                "inspection_minute": inspection.minute,
                "machining_minute": inspection.machining_minute,
                "raw_minute": align,
                "raw_value": raw_value,
                "alarm_open": alarm_open_at(&intervals, align),
                "passed": inspection.passed,
                "spec_revision": inspection.spec_revision,
                "part_number": part_at(&products, align)
            })
        })
        .collect();
    json!({
        "from_minute": from,
        "to_minute": to,
        "point_id": point.id,
        "equipment_id": point.equipment_id,
        "unit": point.unit,
        "high_limit": point.high_limit,
        "sample_count": good.len(),
        "expected_samples": expected,
        "coverage": if expected == 0 { Value::Null } else { json!(good.len() as f64 / expected as f64) },
        "peak": peak,
        "over_limit_minutes": over_limit,
        "missing_intervals": missing_intervals(&rows, from, to, config.interval_minutes),
        "series": page,
        "next_offset": next_offset,
        "alarms": intervals,
        "alarm_records": alarm_records,
        "associations": associations,
        "spec_segments": specs,
        "product_segments": products,
        "inspection_links": links,
        "quality_groups": {
            "good": group_summary(&groups["good"]),
            "bad": group_summary(&groups["bad"])
        },
        "gaps": gaps,
        "points": config.points.iter().map(|item| json!({
            "point_id": item.id,
            "equipment_id": item.equipment_id,
            "unit": item.unit,
            "high_limit": item.high_limit
        })).collect::<Vec<_>>()
    })
}

pub(crate) fn window_ok(from: u64, to: u64, clock: u64) -> bool {
    from < to && to <= clock + 1 && to - from <= MAX_WINDOW
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_sampling::{Meter, Point};

    fn config() -> Config {
        Config {
            interval_minutes: 1,
            points: vec![Point {
                id: "LOAD".into(),
                equipment_id: "VMC-01".into(),
                unit: "kW".into(),
                running_kw: 60.0,
                idle_kw: 5.0,
                fault_kw: 0.0,
                high_limit: 80.0,
                hysteresis: 2.0,
                diameter_shift_um: None,
            }],
            meters: vec![Meter {
                id: "M-MAIN".into(),
                point_id: "LOAD".into(),
                parent: None,
            }],
            interventions: vec![],
        }
    }

    fn bucket(minute: u64, value: Option<f64>, quality: &str) -> Bucket {
        Bucket {
            point_id: "LOAD".into(),
            minute,
            value,
            quality: quality.into(),
            peak: value,
        }
    }

    #[test]
    fn carry_in_alarm_and_multi_minute_gaps_are_clipped() {
        let alarms = [
            Alarm {
                point_id: "P".into(),
                minute: 2,
                kind: "opened".into(),
            },
            Alarm {
                point_id: "P".into(),
                minute: 13,
                kind: "closed".into(),
            },
        ];
        let (spans, raw) = alarm_intervals(&alarms, "P", 8, 16);
        assert_eq!(
            spans,
            vec![json!({"from_minute":8,"to_minute":13,"closed":true})]
        );
        assert_eq!(raw.len(), 1);
        assert_eq!(
            missing_intervals(&[], 8, 17, 5),
            vec![json!({"from_minute":10,"to_minute":17})]
        );
    }

    fn selection() -> Selection {
        Selection {
            from_minute: Some(0),
            to_minute: Some(5),
            point_id: Some("LOAD".into()),
            equipment_id: None,
            work_order: None,
            limit: Some(50),
            offset: Some(0),
        }
    }

    #[test]
    fn missing_samples_are_not_interpolated_and_peak_survives() {
        let buckets = vec![
            bucket(3, Some(60.0), "good"),
            bucket(1, Some(60.0), "good"),
            bucket(2, None, "missing"),
            bucket(2, Some(95.0), "good"),
            bucket(4, Some(40.0), "bad"),
        ];
        let result = compose(&config(), &buckets, &[], &[], 0, 5, &selection());
        assert_eq!(result["series"][1]["minute"], 2);
        assert_eq!(result["series"][1]["value"], 95.0);
        assert_eq!(result["peak"], 95.0);
        assert_eq!(result["series"][3]["value"], Value::Null);
        assert_eq!(result["series"][3]["interpolated"], false);
        assert_eq!(result["over_limit_minutes"], 1);
        assert!(
            result["missing_intervals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap["from_minute"] == 4)
        );
    }

    #[test]
    fn overlapping_orders_stay_unassigned_and_unknown_point_is_rejected() {
        let events = vec![
            Event {
                cursor: 1,
                minute: 2,
                kind: INSPECTION.into(),
                payload: json!({"work_order":"WO-A","equipment_id":"VMC-01","passed":true,"measurement":{"spec_revision":1}}),
            },
            Event {
                cursor: 2,
                minute: 2,
                kind: INSPECTION.into(),
                payload: json!({"work_order":"WO-B","equipment_id":"VMC-01","passed":false,"measurement":{"spec_revision":2}}),
            },
        ];
        let alarms = vec![
            Alarm {
                point_id: "LOAD".into(),
                minute: 2,
                kind: "opened".into(),
            },
            Alarm {
                point_id: "LOAD".into(),
                minute: 3,
                kind: "closed".into(),
            },
            Alarm {
                point_id: "LOAD".into(),
                minute: 2,
                kind: "opened".into(),
            },
        ];
        let buckets = vec![bucket(2, Some(95.0), "good"), bucket(3, Some(60.0), "good")];
        let result = compose(&config(), &buckets, &alarms, &events, 0, 5, &selection());
        assert_eq!(result["associations"][0]["work_order"], Value::Null);
        assert_eq!(
            result["associations"][0]["match_basis"],
            "overlapping_work_orders"
        );
        assert_eq!(result["alarm_records"].as_array().unwrap().len(), 3);
        assert_eq!(result["alarms"].as_array().unwrap().len(), 1);
        assert_eq!(result["spec_segments"].as_array().unwrap().len(), 2);
        let mut unknown = selection();
        unknown.point_id = Some("OTHER".into());
        assert_eq!(
            compose(&config(), &buckets, &[], &[], 0, 5, &unknown)["error"],
            "INVALID_ARGUMENT"
        );
        assert!(window_ok(0, 5, 4));
        assert!(!window_ok(0, 2000, 4));
    }

    #[test]
    fn committed_samples_with_no_over_limit_report_true_zero() {
        let buckets = vec![bucket(1, Some(60.0), "good"), bucket(2, Some(60.0), "good")];
        let result = compose(&config(), &buckets, &[], &[], 1, 3, &selection());
        assert_eq!(result["sample_count"], 2);
        assert_eq!(result["over_limit_minutes"], 0);
        assert_eq!(result["peak"], 60.0);
    }

    #[test]
    fn qa_inspection_follows_machining_device_across_changeover() {
        let events = vec![
            Event {
                cursor: 1,
                minute: 2,
                kind: MACHINING_COMPLETED_EVENT.into(),
                payload: json!({"completions":[{"work_order":"WO-1","device":"VMC-01","work_center":"WA-VMC","quantity":1}]}),
            },
            Event {
                cursor: 2,
                minute: 3,
                kind: CHANGEOVER_STARTED.into(),
                payload: json!({
                    "changeover_id":"VMC-01-CO-1",
                    "equipment_id":"VMC-01",
                    "from_part_number":"PART-A",
                    "to_part_number":"PART-B"
                }),
            },
            Event {
                cursor: 3,
                minute: 4,
                kind: INSPECTION.into(),
                payload: json!({
                    "work_order":"WO-1",
                    "equipment_id":"QA-BENCH-01",
                    "passed":false,
                    "measurement":{"spec_revision":1}
                }),
            },
            Event {
                cursor: 4,
                minute: 5,
                kind: CHANGEOVER_COMPLETED.into(),
                payload: json!({
                    "changeover_id":"VMC-01-CO-1",
                    "equipment_id":"VMC-01",
                    "from_part_number":"PART-A",
                    "to_part_number":"PART-B"
                }),
            },
            Event {
                cursor: 5,
                minute: 6,
                kind: MACHINING_COMPLETED_EVENT.into(),
                payload: json!({"completions":[{"work_order":"WO-2","device":"VMC-01","work_center":"WA-VMC","quantity":1}]}),
            },
            Event {
                cursor: 6,
                minute: 7,
                kind: INSPECTION.into(),
                payload: json!({
                    "work_order":"WO-2",
                    "equipment_id":"QA-BENCH-01",
                    "passed":true,
                    "measurement":{"spec_revision":2}
                }),
            },
        ];
        let alarms = vec![
            Alarm {
                point_id: "LOAD".into(),
                minute: 2,
                kind: "opened".into(),
            },
            Alarm {
                point_id: "LOAD".into(),
                minute: 3,
                kind: "closed".into(),
            },
        ];
        let buckets = vec![bucket(2, Some(95.0), "good"), bucket(6, Some(60.0), "good")];
        let mut window = selection();
        window.to_minute = Some(8);
        let result = compose(&config(), &buckets, &alarms, &events, 0, 8, &window);
        assert_eq!(result["associations"][0]["work_order"], "WO-1");
        assert_eq!(
            result["associations"][0]["match_basis"],
            "single_inspection"
        );
        assert_eq!(result["spec_segments"].as_array().unwrap().len(), 2);
        assert_eq!(result["spec_segments"][0]["spec_revision"], 1);
        assert_eq!(result["spec_segments"][1]["spec_revision"], 2);
        assert_eq!(result["product_segments"][0]["part_number"], "PART-A");
        assert_eq!(result["product_segments"][1]["phase"], "changeover");
        assert_eq!(result["product_segments"][2]["part_number"], "PART-B");
        let links = result["inspection_links"].as_array().unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0]["work_order"], "WO-1");
        assert_eq!(links[0]["inspection_minute"], 4);
        assert_eq!(links[0]["machining_minute"], 2);
        assert_eq!(links[0]["raw_value"], 95.0);
        assert_eq!(links[0]["alarm_open"], true);
        assert_eq!(links[0]["part_number"], "PART-A");
        assert_eq!(links[1]["part_number"], "PART-B");
        assert_eq!(links[1]["spec_revision"], 2);
        assert_eq!(links[1]["raw_value"], 60.0);
        assert_eq!(links[1]["alarm_open"], false);
        assert_eq!(result["quality_groups"]["bad"]["mean"], 95.0);
        assert_eq!(result["quality_groups"]["good"]["mean"], 60.0);
    }
}
