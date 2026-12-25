//! SPC charts, process capability and same-basis improvement comparison.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) use mom_mcp::mes_world::{QUALITY_SPC as OPERATION, QUALITY_SPC_CONTRACT as CONTRACT};

pub(crate) const LABEL: &str = mom_mcp::mes_world::QUALITY_SPC_LABEL;
const RULE_VERSION: &str = "point_beyond_3sigma_v1";
const PAGE: u64 = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub attribute_offset: Option<usize>,
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub baseline_from_minute: Option<u64>,
    pub baseline_to_minute: Option<u64>,
    pub before_from_minute: Option<u64>,
    pub before_to_minute: Option<u64>,
    pub after_from_minute: Option<u64>,
    pub after_to_minute: Option<u64>,
    pub characteristic: Option<String>,
    pub operation: Option<String>,
    pub equipment_id: Option<String>,
    pub work_order: Option<String>,
    pub unit: Option<String>,
}

#[derive(Clone)]
struct Point {
    minute: u64,
    sample_id: String,
    subgroup: Option<u64>,
    characteristic: String,
    value: f64,
    unit: Option<String>,
    spec_revision: Option<u64>,
    lower: Option<f64>,
    upper: Option<f64>,
}

pub(crate) fn capability(
    mean: f64,
    within_sigma: f64,
    overall_sigma: f64,
    lower: Option<f64>,
    upper: Option<f64>,
) -> Value {
    if within_sigma == 0.0 || overall_sigma == 0.0 {
        return json!({
            "cp": null, "cpk": null, "pp": null, "ppk": null,
            "status": "zero_variance", "certified": false
        });
    }
    let (cp, cpk) = indices(mean, within_sigma, lower, upper);
    let (pp, ppk) = indices(mean, overall_sigma, lower, upper);
    let status = if lower.is_none() && upper.is_none() {
        "specification_missing"
    } else if lower.is_none() || upper.is_none() {
        "one_sided"
    } else {
        "computed"
    };
    json!({
        "cp": cp,
        "cpk": cpk,
        "pp": pp,
        "ppk": ppk,
        "within_sigma": within_sigma,
        "overall_sigma": overall_sigma,
        "mean": mean,
        "lower": lower,
        "upper": upper,
        "status": status,
        "certified": false
    })
}

fn indices(
    mean: f64,
    sigma: f64,
    lower: Option<f64>,
    upper: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    match (lower, upper) {
        (Some(lower), Some(upper)) if upper > lower => {
            let cp = (upper - lower) / (6.0 * sigma);
            let cpk = ((upper - mean) / (3.0 * sigma)).min((mean - lower) / (3.0 * sigma));
            (Some(cp), Some(cpk))
        }
        (Some(lower), None) => (None, Some((mean - lower) / (3.0 * sigma))),
        (None, Some(upper)) => (None, Some((upper - mean) / (3.0 * sigma))),
        _ => (None, None),
    }
}

fn micrometers(unit: &str) -> Option<f64> {
    match unit {
        "um" | "µm" => Some(1.0),
        "mm" => Some(1000.0),
        "cm" => Some(10_000.0),
        _ => None,
    }
}

fn convert(value: f64, from: &str, to: &str) -> Option<f64> {
    Some(value * micrometers(from)? / micrometers(to)?)
}

fn measurement_selection(
    selection: &Selection,
    from: u64,
    to: u64,
    offset: u64,
) -> crate::quality_measurements::Selection {
    crate::quality_measurements::Selection {
        from_minute: Some(from),
        to_minute: Some(to),
        characteristic: selection.characteristic.clone(),
        operation: selection.operation.clone(),
        equipment_id: selection.equipment_id.clone(),
        work_order: selection.work_order.clone(),
        unit: selection.unit.clone(),
        limit: Some(PAGE),
        offset: Some(offset),
    }
}

fn load_points(events: &[Event], from: u64, to: u64, selection: &Selection) -> (Vec<Point>, Value) {
    let mut offset = 0;
    let mut points = Vec::new();
    let mut last = json!({});
    loop {
        let page = crate::quality_measurements::compose(
            events,
            from,
            to,
            &measurement_selection(selection, from, to, offset),
        );
        for row in page["series"].as_array().into_iter().flatten() {
            if row["stage"].as_str() == Some("reinspection") {
                continue;
            }
            let Some(value) = row["value"].as_f64() else {
                continue;
            };
            let recorded_unit = row["recorded_unit"].as_str();
            let target_unit = selection.unit.as_deref().or(recorded_unit);
            let convert_limit = |limit: Option<f64>| match (limit, recorded_unit, target_unit) {
                (Some(limit), Some(from), Some(to)) if from != to => convert(limit, from, to),
                (limit, _, _) => limit,
            };
            points.push(Point {
                minute: row["minute"].as_u64().unwrap_or(0),
                sample_id: row["sample_id"].as_str().unwrap_or("").to_owned(),
                subgroup: row["subgroup"].as_u64(),
                characteristic: row["characteristic"].as_str().unwrap_or("").to_owned(),
                value,
                unit: target_unit.map(str::to_owned),
                spec_revision: row["spec_revision"].as_u64(),
                lower: convert_limit(row["lower"].as_f64()),
                upper: convert_limit(row["upper"].as_f64()),
            });
        }
        let next = page["next_offset"].as_u64();
        last = page;
        let Some(next) = next else {
            break;
        };
        offset = next;
    }
    (points, last)
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn sample_sigma(values: &[f64]) -> Option<f64> {
    let mean = mean(values)?;
    if values.len() < 2 {
        return None;
    }
    let variance = values
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / (values.len() - 1) as f64;
    Some(variance.sqrt())
}

fn d2(n: usize) -> Option<f64> {
    match n {
        2 => Some(1.128),
        3 => Some(1.693),
        4 => Some(2.059),
        5 => Some(2.326),
        6 => Some(2.534),
        7 => Some(2.704),
        8 => Some(2.847),
        9 => Some(2.970),
        10 => Some(3.078),
        _ => None,
    }
}

fn c4(n: usize) -> Option<f64> {
    match n {
        2 => Some(0.7979),
        3 => Some(0.8862),
        4 => Some(0.9213),
        5 => Some(0.9400),
        6 => Some(0.9515),
        7 => Some(0.9594),
        8 => Some(0.9650),
        9 => Some(0.9693),
        10 => Some(0.9727),
        _ => None,
    }
}

fn subgroups(points: &[Point]) -> BTreeMap<u64, Vec<f64>> {
    let mut groups = BTreeMap::new();
    for (index, point) in points.iter().enumerate() {
        let key = point.subgroup.unwrap_or(index as u64 + 1);
        groups.entry(key).or_insert_with(Vec::new).push(point.value);
    }
    groups
}

/// Drop an unfinished subgroup at the end of a window and report how many samples it held.
/// `size` is the expected subgroup size. Without it, at least two equal subgroups must
/// establish the size; other unequal subgroups are left for the caller to refuse.
fn without_incomplete_tail(points: &[Point], size: Option<usize>) -> (Vec<Point>, usize) {
    let unchanged = || (points.to_vec(), 0);
    if points.iter().any(|point| point.subgroup.is_none()) {
        return unchanged();
    }
    let mut groups = subgroups(points);
    let Some((tail, values)) = groups.pop_last() else {
        return unchanged();
    };
    let size = size.or_else(|| {
        let sizes: BTreeSet<_> = groups.values().map(Vec::len).collect();
        (groups.len() >= 2 && sizes.len() == 1).then(|| sizes.into_iter().next().unwrap())
    });
    if size.is_none_or(|size| values.len() >= size) {
        return unchanged();
    }
    let kept = points
        .iter()
        .filter(|point| point.subgroup != Some(tail))
        .cloned()
        .collect();
    (kept, values.len())
}

/// Size shared by every registered subgroup, if there is one.
fn uniform_size(points: &[Point]) -> Option<usize> {
    if points.iter().any(|point| point.subgroup.is_none()) {
        return None;
    }
    let sizes: BTreeSet<_> = subgroups(points).values().map(Vec::len).collect();
    (sizes.len() == 1).then(|| sizes.into_iter().next().unwrap())
}

fn chart(points: &[Point], baseline: &[Point]) -> Value {
    let (baseline, baseline_excluded) = without_incomplete_tail(baseline, None);
    let (points, excluded) = without_incomplete_tail(points, uniform_size(&baseline));
    let mut result = complete_chart(&points, &baseline);
    result["excluded_tail_samples"] = json!(excluded);
    result["baseline_excluded_tail_samples"] = json!(baseline_excluded);
    result
}

fn complete_chart(points: &[Point], baseline: &[Point]) -> Value {
    let characteristics: BTreeSet<_> = baseline
        .iter()
        .chain(points)
        .map(|point| point.characteristic.as_str())
        .collect();
    let mut limitations = Vec::new();
    if characteristics.len() > 1 {
        limitations.push("mixed_characteristics");
        return json!({
            "chart": null,
            "rule_version": RULE_VERSION,
            "points": [],
            "limitations": limitations
        });
    }
    let baseline_groups = subgroups(baseline);
    let sizes: BTreeSet<_> = baseline_groups.values().map(Vec::len).collect();
    if baseline.len() < 2 {
        limitations.push("sample_insufficient");
        return json!({
            "chart": null,
            "rule_version": RULE_VERSION,
            "points": [],
            "limitations": limitations
        });
    }
    let individuals = (sizes.len() == 1 && sizes.contains(&1))
        || (baseline.iter().all(|point| point.subgroup.is_none())
            && baseline_groups.len() == baseline.len());
    if individuals {
        return individuals_chart(points, baseline, limitations);
    }
    if sizes.len() != 1 {
        limitations.push("variable_subgroup");
        return json!({
            "chart": null,
            "rule_version": RULE_VERSION,
            "points": [],
            "limitations": limitations
        });
    }
    let n = *sizes.iter().next().unwrap();
    if n < 2 || baseline_groups.len() < 2 {
        limitations.push("subgroup_insufficient");
        return json!({
            "chart": null,
            "rule_version": RULE_VERSION,
            "points": [],
            "limitations": limitations
        });
    }
    if n <= 8 {
        xbar_chart(points, baseline, n, false, limitations)
    } else {
        xbar_chart(points, baseline, n, true, limitations)
    }
}

fn individuals_chart(points: &[Point], baseline: &[Point], mut limitations: Vec<&str>) -> Value {
    let values: Vec<f64> = baseline.iter().map(|point| point.value).collect();
    let center = mean(&values).unwrap_or(0.0);
    let ranges: Vec<f64> = values
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .collect();
    let mr = mean(&ranges).unwrap_or(0.0);
    if mr == 0.0 {
        limitations.push("zero_variance");
    }
    let sigma = mr / 1.128;
    let plotted: Vec<Value> = points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            let beyond = sigma > 0.0 && (point.value - center).abs() > 3.0 * sigma;
            json!({
                "minute": point.minute,
                "sample_id": point.sample_id,
                "value": point.value,
                "moving_range": index.checked_sub(1).map(|prev| (point.value - points[prev].value).abs()),
                "beyond_limit": beyond
            })
        })
        .collect();
    json!({
        "chart": "I-MR",
        "rule_version": RULE_VERSION,
        "center": center,
        "ucl": center + 3.0 * sigma,
        "lcl": center - 3.0 * sigma,
        "moving_range_center": mr,
        "moving_range_ucl": 3.267 * mr,
        "sigma": sigma,
        "control_limit_method": "moving_range_over_d2",
        "points": plotted,
        "limitations": limitations
    })
}

fn xbar_chart(
    points: &[Point],
    baseline: &[Point],
    n: usize,
    use_s: bool,
    mut limitations: Vec<&str>,
) -> Value {
    let groups = subgroups(baseline);
    let means: Vec<f64> = groups.values().filter_map(|values| mean(values)).collect();
    let center = mean(&means).unwrap_or(0.0);
    let spreads: Vec<f64> = groups
        .values()
        .map(|values| {
            if use_s {
                sample_sigma(values).unwrap_or(0.0)
            } else {
                values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                    - values.iter().copied().fold(f64::INFINITY, f64::min)
            }
        })
        .collect();
    let spread = mean(&spreads).unwrap_or(0.0);
    let sigma = if use_s {
        c4(n).map(|factor| spread / factor)
    } else {
        d2(n).map(|factor| spread / factor)
    };
    let Some(sigma) = sigma.filter(|value| *value > 0.0) else {
        limitations.push(if sigma.is_none() {
            "subgroup_insufficient"
        } else {
            "zero_variance"
        });
        return json!({
            "chart": if use_s { "Xbar-S" } else { "Xbar-R" },
            "rule_version": RULE_VERSION,
            "points": [],
            "limitations": limitations
        });
    };
    let monitor = subgroups(points);
    let plotted: Vec<Value> = monitor
        .iter()
        .map(|(key, values)| {
            let value = mean(values).unwrap_or(0.0);
            json!({
                "subgroup": key,
                "value": value,
                "n": values.len(),
                "beyond_limit": (value - center).abs() > 3.0 * sigma
            })
        })
        .collect();
    json!({
        "chart": if use_s { "Xbar-S" } else { "Xbar-R" },
        "rule_version": RULE_VERSION,
        "center": center,
        "ucl": center + 3.0 * sigma,
        "lcl": center - 3.0 * sigma,
        "sigma": sigma,
        "subgroup_size": n,
        "control_limit_method": if use_s { "average_s_over_c4" } else { "average_r_over_d2" },
        "points": plotted,
        "limitations": limitations
    })
}

struct AttributeSample {
    minute: u64,
    work_order: String,
    inspection_id: Option<String>,
    inspected: u64,
    defective: u64,
    defects: u64,
}

fn attribute_samples(
    events: &[Event],
    from: u64,
    to: u64,
    selection: &Selection,
) -> (Vec<AttributeSample>, Vec<&'static str>) {
    let mut samples = Vec::new();
    let mut limitations = Vec::new();
    for event in events {
        if event.kind != crate::quality_facts::INSPECTION || !(from..to).contains(&event.minute) {
            continue;
        }
        let payload = &event.payload;
        if payload["stage"].as_str() == Some("reinspection") {
            continue;
        }
        if selection
            .operation
            .as_deref()
            .is_some_and(|value| payload["operation"].as_str() != Some(value))
            || selection
                .equipment_id
                .as_deref()
                .is_some_and(|value| payload["equipment_id"].as_str() != Some(value))
            || selection
                .work_order
                .as_deref()
                .is_some_and(|value| payload["work_order"].as_str() != Some(value))
        {
            continue;
        }
        let Some(work_order) = payload["work_order"]
            .as_str()
            .filter(|value| !value.is_empty())
        else {
            limitations.push("attribute_denominator_missing");
            continue;
        };
        let Some(inspected) = payload["quantity"]
            .as_u64()
            .filter(|quantity| *quantity > 0)
        else {
            limitations.push("attribute_denominator_missing");
            continue;
        };
        let defective = match payload["result"].as_str() {
            Some("fail") => inspected,
            Some("pass") => 0,
            _ => {
                limitations.push("attribute_result_missing");
                continue;
            }
        };
        let defects = payload["failed_characteristics"]
            .as_array()
            .map(|items| items.len() as u64)
            .unwrap_or(0);
        samples.push(AttributeSample {
            minute: event.minute,
            work_order: work_order.to_owned(),
            inspection_id: payload["inspection_id"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            inspected,
            defective,
            defects,
        });
    }
    (samples, limitations)
}

fn constant_sample(samples: &[AttributeSample]) -> Option<u64> {
    let mut sizes = samples.iter().map(|sample| sample.inspected);
    let first = sizes.next()?;
    sizes.all(|size| size == first).then_some(first)
}

fn beyond(value: f64, lcl: f64, ucl: f64) -> bool {
    value > ucl || value < lcl
}

fn attribute_chart(
    events: &[Event],
    from: u64,
    to: u64,
    baseline_from: u64,
    baseline_to: u64,
    selection: &Selection,
) -> Value {
    let yield_read = crate::quality_yield::compose(
        events,
        from,
        to,
        &crate::quality_yield::Selection {
            from_minute: Some(from),
            to_minute: Some(to),
            operation: selection.operation.clone(),
            equipment_id: selection.equipment_id.clone(),
            work_order: selection.work_order.clone(),
        },
    );
    let inspected = yield_read["inspected_quantity"].as_u64();
    let defective = yield_read["defective_quantity"].as_u64();
    let defects = yield_read["defect_count"].as_u64();
    let mut limitations = Vec::new();
    let p = match (inspected, defective) {
        (Some(n), Some(d)) if n > 0 => Some(d as f64 / n as f64),
        (Some(0), _) => {
            limitations.push("empty_window");
            None
        }
        _ => {
            limitations.push("attribute_denominator_missing");
            None
        }
    };
    let (baseline, baseline_limits) =
        attribute_samples(events, baseline_from, baseline_to, selection);
    let (monitor, monitor_limits) = attribute_samples(events, from, to, selection);
    limitations.extend(baseline_limits);
    limitations.extend(monitor_limits);
    let baseline_inspected: u64 = baseline.iter().map(|sample| sample.inspected).sum();
    let baseline_defective: u64 = baseline.iter().map(|sample| sample.defective).sum();
    let baseline_defects: u64 = baseline.iter().map(|sample| sample.defects).sum();
    let p_bar =
        (baseline_inspected > 0).then_some(baseline_defective as f64 / baseline_inspected as f64);
    let u_bar =
        (baseline_inspected > 0).then_some(baseline_defects as f64 / baseline_inspected as f64);
    if baseline.is_empty() {
        limitations.push("attribute_baseline_missing");
    }
    // Page the four aligned point series only. Limits and totals use the full window.
    let offset = selection
        .attribute_offset
        .unwrap_or_default()
        .min(monitor.len());
    let end = offset.saturating_add(24).min(monitor.len());
    let page = &monitor[offset..end];
    let p_points: Vec<Value> = page
        .iter()
        .map(|sample| {
            let value = sample.defective as f64 / sample.inspected as f64;
            let (lcl, ucl, flag) = match p_bar {
                Some(center) => {
                    let sigma = (center * (1.0 - center) / sample.inspected as f64).sqrt();
                    let lcl = (center - 3.0 * sigma).max(0.0);
                    let ucl = center + 3.0 * sigma;
                    (json!(lcl), json!(ucl), json!(beyond(value, lcl, ucl)))
                }
                None => (Value::Null, Value::Null, Value::Null),
            };
            json!({
                "minute": sample.minute,
                "work_order": sample.work_order,
                "inspection_id": sample.inspection_id,
                "inspected": sample.inspected,
                "defective": sample.defective,
                "value": value,
                "lcl": lcl,
                "ucl": ucl,
                "beyond_limit": flag
            })
        })
        .collect();
    let u_points: Vec<Value> = page
        .iter()
        .map(|sample| {
            let value = sample.defects as f64 / sample.inspected as f64;
            let (lcl, ucl, flag) = match u_bar {
                Some(center) => {
                    let sigma = (center / sample.inspected as f64).sqrt();
                    let lcl = (center - 3.0 * sigma).max(0.0);
                    let ucl = center + 3.0 * sigma;
                    (json!(lcl), json!(ucl), json!(beyond(value, lcl, ucl)))
                }
                None => (Value::Null, Value::Null, Value::Null),
            };
            json!({
                "minute": sample.minute,
                "work_order": sample.work_order,
                "inspection_id": sample.inspection_id,
                "inspected": sample.inspected,
                "defects": sample.defects,
                "value": value,
                "lcl": lcl,
                "ucl": ucl,
                "beyond_limit": flag
            })
        })
        .collect();
    let baseline_n = constant_sample(&baseline);
    let monitor_n = constant_sample(&monitor);
    let constant_n = baseline_n.filter(|size| monitor_n == Some(*size) || monitor.is_empty());
    if !baseline.is_empty() && constant_n.is_none() {
        limitations.push("variable_sample_size");
    }
    let np_limits = match (p_bar, constant_n) {
        (Some(center), Some(n)) => {
            let np_bar = n as f64 * center;
            let sigma = (n as f64 * center * (1.0 - center)).sqrt();
            Some((
                np_bar,
                (np_bar - 3.0 * sigma).max(0.0),
                np_bar + 3.0 * sigma,
            ))
        }
        _ => None,
    };
    let c_bar = (!baseline.is_empty()).then_some(baseline_defects as f64 / baseline.len() as f64);
    let c_limits = match (c_bar, constant_n) {
        (Some(center), Some(_)) => {
            let sigma = center.sqrt();
            Some((
                center,
                (center - 3.0 * sigma).max(0.0),
                center + 3.0 * sigma,
            ))
        }
        _ => None,
    };
    let np_points: Vec<Value> = page
        .iter()
        .map(|sample| {
            let (lcl, ucl, flag) = match np_limits {
                Some((_, lcl, ucl)) => (
                    json!(lcl),
                    json!(ucl),
                    json!(beyond(sample.defective as f64, lcl, ucl)),
                ),
                None => (Value::Null, Value::Null, Value::Null),
            };
            json!({
                "minute": sample.minute,
                "work_order": sample.work_order,
                "inspection_id": sample.inspection_id,
                "inspected": sample.inspected,
                "value": sample.defective,
                "lcl": lcl,
                "ucl": ucl,
                "beyond_limit": flag
            })
        })
        .collect();
    let c_points: Vec<Value> = page
        .iter()
        .map(|sample| {
            let (lcl, ucl, flag) = match c_limits {
                Some((_, lcl, ucl)) => (
                    json!(lcl),
                    json!(ucl),
                    json!(beyond(sample.defects as f64, lcl, ucl)),
                ),
                None => (Value::Null, Value::Null, Value::Null),
            };
            json!({
                "minute": sample.minute,
                "work_order": sample.work_order,
                "inspection_id": sample.inspection_id,
                "inspected": sample.inspected,
                "value": sample.defects,
                "lcl": lcl,
                "ucl": ucl,
                "beyond_limit": flag
            })
        })
        .collect();
    limitations.sort_unstable();
    limitations.dedup();
    json!({
        "point_count": monitor.len(),
        "next_attribute_offset": (end < monitor.len()).then_some(end),
        "p": {
            "chart":"p",
            "inspected": inspected,
            "defective": defective,
            "proportion": p,
            "center": p_bar,
            "variable_limits": true,
            "points": p_points
        },
        "np": {
            "chart":"np",
            "inspected": inspected,
            "defective": defective,
            "center": np_limits.map(|limits| limits.0),
            "lcl": np_limits.map(|limits| limits.1),
            "ucl": np_limits.map(|limits| limits.2),
            "points": np_points
        },
        "c": {
            "chart":"c",
            "defects": defects,
            "center": c_limits.map(|limits| limits.0),
            "lcl": c_limits.map(|limits| limits.1),
            "ucl": c_limits.map(|limits| limits.2),
            "points": c_points
        },
        "u": {
            "chart":"u",
            "inspected": inspected,
            "defects": defects,
            "per_unit": match (inspected, defects) {
                (Some(n), Some(d)) if n > 0 => Some(d as f64 / n as f64),
                _ => None
            },
            "center": u_bar,
            "variable_limits": true,
            "points": u_points
        },
        "rule_version": RULE_VERSION,
        "limitations": limitations
    })
}

fn specs_differ(baseline: &[Point], points: &[Point]) -> bool {
    if baseline.is_empty() || points.is_empty() {
        return false;
    }
    let baseline_revisions: BTreeSet<_> =
        baseline.iter().map(|point| point.spec_revision).collect();
    let monitor_revisions: BTreeSet<_> = points.iter().map(|point| point.spec_revision).collect();
    let (baseline_lower, baseline_upper, _) = spec_of(baseline);
    let (monitor_lower, monitor_upper, _) = spec_of(points);
    baseline_revisions != monitor_revisions
        || baseline_lower != monitor_lower
        || baseline_upper != monitor_upper
}

fn spec_of(points: &[Point]) -> (Option<f64>, Option<f64>, bool) {
    let revisions: BTreeSet<_> = points
        .iter()
        .filter_map(|point| point.spec_revision)
        .collect();
    let mixed = revisions.len() > 1
        || points
            .windows(2)
            .any(|pair| pair[0].lower != pair[1].lower || pair[0].upper != pair[1].upper);
    let lower = points.first().and_then(|point| point.lower);
    let upper = points.first().and_then(|point| point.upper);
    (lower, upper, mixed)
}

fn capability_from(points: &[Point], baseline: &[Point], study: Option<&Value>) -> Value {
    let msa_trusted = study.is_some();
    let mut limitations = Vec::new();
    if points.len() < 2 || baseline.len() < 2 {
        limitations.push("sample_insufficient");
    }
    let characteristics: BTreeSet<_> = baseline
        .iter()
        .chain(points)
        .map(|point| point.characteristic.as_str())
        .collect();
    if characteristics.len() > 1 {
        limitations.push("mixed_characteristics");
    }
    let (_, _, baseline_mixed) = spec_of(baseline);
    let (_, _, monitor_mixed) = spec_of(points);
    if baseline_mixed || monitor_mixed {
        limitations.push("mixed_specifications");
    } else if specs_differ(baseline, points) {
        limitations.push("specification_changed");
    }
    let (lower, upper, _) = spec_of(baseline);
    if lower.is_none() && upper.is_none() {
        limitations.push("specification_missing");
    }
    if !msa_trusted {
        limitations.push("measurement_system_untrusted");
    }
    let values: Vec<f64> = points.iter().map(|point| point.value).collect();
    // Only the within-subgroup spread needs complete subgroups; mean and overall sigma
    // keep every sample.
    let (complete, baseline_excluded) = without_incomplete_tail(baseline, None);
    let baseline_values: Vec<f64> = complete.iter().map(|point| point.value).collect();
    let mean = mean(&values);
    let overall = sample_sigma(&values);
    let groups = subgroups(&complete);
    let sizes: BTreeSet<_> = groups.values().map(Vec::len).collect();
    let within = if (sizes.len() == 1 && sizes.contains(&1))
        || complete.iter().all(|point| point.subgroup.is_none())
    {
        let ranges: Vec<f64> = baseline_values
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .collect();
        mean_or_none(&ranges).map(|mr| mr / 1.128)
    } else if sizes.len() == 1 {
        let n = *sizes.iter().next().unwrap();
        let ranges: Vec<f64> = groups
            .values()
            .map(|values| {
                values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                    - values.iter().copied().fold(f64::INFINITY, f64::min)
            })
            .collect();
        mean_or_none(&ranges).and_then(|range| d2(n).map(|factor| range / factor))
    } else {
        None
    };
    if within.is_none() {
        limitations.push("within_sigma_unavailable");
    }
    if overall == Some(0.0) || within == Some(0.0) {
        limitations.push("zero_variance");
    }
    let unstable = chart(points, baseline)["points"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|point| point["beyond_limit"] == true);
    if unstable {
        limitations.push("unstable");
    }
    let blocked = limitations.iter().any(|item| {
        matches!(
            *item,
            "sample_insufficient"
                | "mixed_specifications"
                | "specification_changed"
                | "mixed_characteristics"
                | "specification_missing"
                | "zero_variance"
                | "within_sigma_unavailable"
        )
    });
    let mut result = if blocked {
        json!({
            "cp": null, "cpk": null, "pp": null, "ppk": null,
            "status": limitations.first().copied().unwrap_or("limited"),
            "certified": false
        })
    } else {
        capability(
            mean.unwrap_or(0.0),
            within.unwrap_or(0.0),
            overall.unwrap_or(0.0),
            lower,
            upper,
        )
    };
    if unstable || !msa_trusted {
        result["certified"] = json!(false);
        if result["status"] == "computed" {
            result["status"] = json!("limited");
        }
    }
    result["limitations"] = json!(limitations);
    result["measurement_study"] = json!(study);
    result["baseline_excluded_tail_samples"] = json!(baseline_excluded);
    result["specification_limits_are_not_control_limits"] = json!(true);
    result
}

fn mean_or_none(values: &[f64]) -> Option<f64> {
    mean(values)
}

fn window_pair(from: Option<u64>, to: Option<u64>, clock: u64) -> Result<Option<(u64, u64)>, ()> {
    match (from, to) {
        (None, None) => Ok(None),
        (Some(from), Some(to)) if from < to && to <= clock + 1 => Ok(Some((from, to))),
        _ => Err(()),
    }
}

fn comparison(events: &[Event], clock: u64, selection: &Selection) -> Value {
    let before = window_pair(
        selection.before_from_minute,
        selection.before_to_minute,
        clock,
    );
    let after = window_pair(
        selection.after_from_minute,
        selection.after_to_minute,
        clock,
    );
    let (Ok(before), Ok(after)) = (before, after) else {
        return json!({"error":"INVALID_ARGUMENT"});
    };
    let (Some((before_from, before_to)), Some((after_from, after_to))) = (before, after) else {
        if before.is_some() || after.is_some() {
            return json!({"error":"INVALID_ARGUMENT"});
        }
        return Value::Null;
    };
    let (before_points, _) = load_points(events, before_from, before_to, selection);
    let (after_points, _) = load_points(events, after_from, after_to, selection);
    let before_specs: BTreeSet<_> = before_points
        .iter()
        .map(|point| point.spec_revision)
        .collect();
    let after_specs: BTreeSet<_> = after_points
        .iter()
        .map(|point| point.spec_revision)
        .collect();
    let before_units: BTreeSet<_> = before_points
        .iter()
        .map(|point| point.unit.clone())
        .collect();
    let after_units: BTreeSet<_> = after_points
        .iter()
        .map(|point| point.unit.clone())
        .collect();
    let before_chars: BTreeSet<_> = before_points
        .iter()
        .map(|point| point.characteristic.clone())
        .collect();
    let after_chars: BTreeSet<_> = after_points
        .iter()
        .map(|point| point.characteristic.clone())
        .collect();
    let same = before_specs == after_specs
        && before_units == after_units
        && before_chars == after_chars
        && before_chars.len() <= 1;
    let before_values: Vec<f64> = before_points.iter().map(|point| point.value).collect();
    let after_values: Vec<f64> = after_points.iter().map(|point| point.value).collect();
    let before_mean = mean(&before_values);
    let after_mean = mean(&after_values);
    let before_sigma = sample_sigma(&before_values);
    let after_sigma = sample_sigma(&after_values);
    let effect = match (before_mean, after_mean, before_sigma, after_sigma) {
        (Some(left), Some(right), Some(left_sigma), Some(right_sigma))
            if before_values.len() > 1 && after_values.len() > 1 =>
        {
            let pooled = (((before_values.len() - 1) as f64 * left_sigma.powi(2)
                + (after_values.len() - 1) as f64 * right_sigma.powi(2))
                / (before_values.len() + after_values.len() - 2) as f64)
                .sqrt();
            if pooled > 0.0 {
                Some((right - left) / pooled)
            } else {
                None
            }
        }
        _ => None,
    };
    let interval = match (before_mean, after_mean, before_sigma, after_sigma) {
        (Some(left), Some(right), Some(left_sigma), Some(right_sigma))
            if before_values.len() > 1 && after_values.len() > 1 =>
        {
            let se = (left_sigma.powi(2) / before_values.len() as f64
                + right_sigma.powi(2) / after_values.len() as f64)
                .sqrt();
            let delta = right - left;
            Some(
                json!({"low": delta - 1.96 * se, "high": delta + 1.96 * se, "method": "welch_normal"}),
            )
        }
        _ => None,
    };
    json!({
        "same_basis": same,
        "improvement_claimed": false,
        "before_count": before_points.len(),
        "after_count": after_points.len(),
        "before_mean": before_mean,
        "after_mean": after_mean,
        "effect_size": if same { effect } else { None },
        "mean_difference_interval": if same { interval } else { None },
        "limitation": if same { Value::Null } else { json!("basis_changed") }
    })
}

pub(crate) fn compose(
    events: &[Event],
    from: u64,
    to: u64,
    clock: u64,
    selection: &Selection,
) -> Value {
    let baseline = window_pair(
        selection.baseline_from_minute,
        selection.baseline_to_minute,
        clock,
    );
    let Ok(baseline) = baseline else {
        return json!({"error":"INVALID_ARGUMENT"});
    };
    let (baseline_from, baseline_to) = baseline.unwrap_or((from, to));
    let compared = comparison(events, clock, selection);
    if compared["error"] == "INVALID_ARGUMENT" {
        return compared;
    }
    let (points, measurements) = load_points(events, from, to, selection);
    let (baseline_points, _) = load_points(events, baseline_from, baseline_to, selection);
    let study = crate::quality_measurements::supporting_study(events, from, to);
    let chart = chart(&points, &baseline_points);
    let capability = capability_from(&points, &baseline_points, study.as_ref());
    let mut gaps = Vec::new();
    if measurements["measurement_count"].is_null() {
        gaps.push("continuous_measurement");
    }
    if points.is_empty() {
        gaps.push("no_measurement_in_window");
    }
    json!({
        "contract": CONTRACT,
        "from_minute": from,
        "to_minute": to,
        "baseline_from_minute": baseline_from,
        "baseline_to_minute": baseline_to,
        "baseline_frozen": selection.baseline_from_minute.is_some(),
        "measurement_count": if measurements["measurement_count"].is_null() {
            Value::Null
        } else {
            json!(points.len())
        },
        "chart": chart,
        "capability": capability,
        "attributes": attribute_chart(events, from, to, baseline_from, baseline_to, selection),
        "comparison": compared,
        "specification": {
            "lower": spec_of(&baseline_points).0,
            "upper": spec_of(&baseline_points).1,
            "mixed": spec_of(&baseline_points).2
                || spec_of(&points).2
                || specs_differ(&baseline_points, &points)
        },
        "control_limits": {
            "center": chart["center"],
            "ucl": chart["ucl"],
            "lcl": chart["lcl"]
        },
        "gaps": gaps
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_capability_matches_independent_indices() {
        let result = capability(101.0, 1.0, 2.0, Some(94.0), Some(106.0));
        assert_eq!(result["cp"], 2.0);
        assert!((result["cpk"].as_f64().unwrap() - 5.0 / 3.0).abs() < 1e-12);
        assert_eq!(result["pp"], 1.0);
        assert!((result["ppk"].as_f64().unwrap() - 5.0 / 6.0).abs() < 1e-12);
        assert_eq!(result["certified"], false);
    }

    #[test]
    fn one_sided_zero_variance_and_missing_spec_stay_limited() {
        let one = capability(101.0, 1.0, 2.0, Some(94.0), None);
        assert!(one["cp"].is_null());
        assert!((one["cpk"].as_f64().unwrap() - 7.0 / 3.0).abs() < 1e-12);
        let zero = capability(101.0, 0.0, 2.0, Some(94.0), Some(106.0));
        assert!(zero["cp"].is_null());
        assert_eq!(zero["status"], "zero_variance");
        let missing = capability(101.0, 1.0, 2.0, None, None);
        assert!(missing["cpk"].is_null());
        assert_eq!(missing["status"], "specification_missing");
    }

    #[test]
    fn individuals_chart_matches_independent_center_and_limits() {
        let baseline = vec![
            point(1, 10.0, None),
            point(2, 12.0, None),
            point(3, 11.0, None),
        ];
        let center = 11.0;
        let moving_range = 1.5;
        let sigma = moving_range / 1.128;
        let chart = individuals_chart(
            &[point(4, 11.5, None), point(5, 20.0, None)],
            &baseline,
            Vec::new(),
        );
        assert_eq!(chart["chart"], "I-MR");
        assert!((chart["center"].as_f64().unwrap() - center).abs() < 1e-12);
        assert!((chart["ucl"].as_f64().unwrap() - (center + 3.0 * sigma)).abs() < 1e-12);
        assert!((chart["lcl"].as_f64().unwrap() - (center - 3.0 * sigma)).abs() < 1e-12);
        assert_eq!(chart["points"][0]["beyond_limit"], false);
        assert_eq!(chart["points"][1]["beyond_limit"], true);
        let later = individuals_chart(&[point(6, 20.0, None)], &baseline, Vec::new());
        assert_eq!(chart["center"], later["center"]);
        assert_eq!(chart["ucl"], later["ucl"]);
    }

    #[test]
    fn xbar_r_matches_independent_subgroup_means() {
        let mut baseline = Vec::new();
        for (index, values) in [
            [10.0, 11.0, 12.0, 13.0, 14.0],
            [11.0, 12.0, 13.0, 14.0, 15.0],
        ]
        .into_iter()
        .enumerate()
        {
            for (offset, value) in values.into_iter().enumerate() {
                baseline.push(point(
                    (index * 5 + offset + 1) as u64,
                    value,
                    Some(index as u64 + 1),
                ));
            }
        }
        let mut monitor = Vec::new();
        for (offset, value) in [20.0, 21.0, 22.0, 23.0, 24.0].into_iter().enumerate() {
            monitor.push(point(20 + offset as u64, value, Some(3)));
        }
        let chart = xbar_chart(&monitor, &baseline, 5, false, Vec::new());
        let center = 12.5;
        let sigma = 4.0 / 2.326;
        assert_eq!(chart["chart"], "Xbar-R");
        assert!((chart["center"].as_f64().unwrap() - center).abs() < 1e-12);
        assert!((chart["ucl"].as_f64().unwrap() - (center + 3.0 * sigma)).abs() < 1e-12);
        assert_eq!(chart["points"][0]["n"], 5);
        assert_eq!(chart["points"][0]["value"], 22.0);
        assert_eq!(chart["points"][0]["beyond_limit"], true);
    }

    #[test]
    fn variable_subgroup_and_changed_basis_stay_limited() {
        let mut points = vec![
            point(1, 10.0, Some(1)),
            point(2, 11.0, Some(1)),
            point(3, 12.0, Some(2)),
        ];
        let limited = chart(&points, &points);
        assert_eq!(limited["limitations"][0], "variable_subgroup");
        points[2].unit = Some("um".into());
        assert_ne!(points[0].unit, points[2].unit);
    }

    /// `count` samples in subgroups of five, starting at subgroup 1, one per minute.
    fn grouped(count: u64) -> Vec<Point> {
        (0..count)
            .map(|i| point(i + 1, 10.0 + (i * 7 % 5) as f64, Some(i / 5 + 1)))
            .collect()
    }

    #[test]
    fn incomplete_last_subgroup_is_excluded_and_disclosed() {
        let study = json!({"minute": 0});
        let full = grouped(15);
        let open = grouped(17);
        let reference = capability_from(&full, &full, Some(&study));
        let result = capability_from(&open, &open, Some(&study));
        assert_eq!(result["status"], "computed", "{result}");
        assert_eq!(result["within_sigma"], reference["within_sigma"]);
        assert_eq!(result["baseline_excluded_tail_samples"], 2);
        assert_eq!(reference["baseline_excluded_tail_samples"], 0);
        // Overall spread still uses all 17 samples.
        let values: Vec<f64> = open.iter().map(|point| point.value).collect();
        assert_eq!(result["overall_sigma"], json!(sample_sigma(&values)));

        let (reference, result) = (chart(&full, &full), chart(&open, &open));
        assert_eq!(result["points"], reference["points"]);
        assert_eq!(result["points"].as_array().unwrap().len(), 3);
        assert_eq!(result["ucl"], reference["ucl"]);
        assert_eq!(result["excluded_tail_samples"], 2);
        assert_eq!(result["limitations"], json!([]));

        // A monitored window is held to the frozen baseline's subgroup size.
        let monitor = chart(&open[10..], &full);
        assert_eq!(monitor["points"].as_array().unwrap().len(), 1);
        assert_eq!(monitor["excluded_tail_samples"], 2);
        assert_eq!(monitor["baseline_excluded_tail_samples"], 0);
    }

    #[test]
    fn unequal_subgroups_before_the_end_stay_refused() {
        let study = json!({"minute": 0});
        let mut gap = grouped(20);
        gap.remove(7);
        let mut gap_and_tail = grouped(22);
        gap_and_tail.remove(7);
        // One complete subgroup does not establish the size.
        for points in [gap, gap_and_tail, grouped(7)] {
            assert_eq!(
                chart(&points, &points)["limitations"][0],
                "variable_subgroup"
            );
            let result = capability_from(&points, &points, Some(&study));
            assert_eq!(result["status"], "within_sigma_unavailable", "{result}");
            assert_eq!(result["baseline_excluded_tail_samples"], 0);
        }
    }

    #[test]
    fn earlier_gauge_study_supports_a_later_specification_window() {
        let plan = |calibrated| crate::quality_facts::sampling::Plan {
            seed: 42,
            disturbed_start: false,
            calibrated,
            missing_trial: false,
            recurring_causes: Vec::new(),
        };
        let good = plan(true);
        // Samples 71 to 100, so revision 2 starts at minute 81 with a new subgroup.
        let mut events: Vec<Event> = (71..=100)
            .map(|n| {
                let mut event = inspection(n, &format!("WO-{n}"), 1, "pass", 0);
                event.payload["measurement"] = good.measure(n, None).evidence;
                event
            })
            .collect();
        let mut selection = spc_selection();
        selection.baseline_from_minute = None;
        selection.baseline_to_minute = None;
        selection.characteristic = Some("height".into());
        let read = |events: &[Event], from, to| compose(events, from, to, 100, &selection);

        let without = read(&events, 81, 101)["capability"].clone();
        assert_eq!(
            without["limitations"],
            json!(["measurement_system_untrusted"])
        );
        assert!(without["measurement_study"].is_null());

        events[1].payload["gauge_study"] = good.study();
        let current = read(&events, 81, 101)["capability"].clone();
        assert_eq!(current["status"], "computed", "{current}");
        assert_eq!(current["cpk"], without["cpk"]);
        assert_eq!(
            current["measurement_study"],
            json!({"minute": 72, "characteristic": "diameter", "in_window": false,
                "later_ineligible_minute": null})
        );
        // The window still may not mix revisions, and a later study cannot vouch backwards.
        assert_eq!(
            read(&events, 76, 101)["capability"]["status"],
            "mixed_specifications"
        );
        assert!(read(&events, 71, 72)["capability"]["measurement_study"].is_null());

        events[15].payload["gauge_study"] = plan(false).study();
        let disclosed = read(&events, 81, 101)["capability"]["measurement_study"].clone();
        assert_eq!(disclosed["minute"], 72);
        assert_eq!(disclosed["later_ineligible_minute"], 86);
    }

    #[test]
    fn monitor_window_mix_or_spec_change_refuses_capability() {
        let mut baseline = vec![point(1, 10.0, None), point(2, 12.0, None)];
        let frozen = chart(&[point(3, 11.0, None)], &baseline);
        let mut mixed_monitor = vec![point(4, 11.0, None), point(5, 11.5, None)];
        mixed_monitor[1].spec_revision = Some(2);
        mixed_monitor[1].upper = Some(20.0);
        let mixed = capability_from(&mixed_monitor, &baseline, Some(&json!({})));
        assert!(mixed["cp"].is_null());
        assert_eq!(mixed["status"], "mixed_specifications");
        let mut changed = vec![point(6, 11.0, None), point(7, 12.0, None)];
        for item in &mut changed {
            item.spec_revision = Some(2);
            item.upper = Some(20.0);
        }
        let refused = capability_from(&changed, &baseline, Some(&json!({})));
        assert!(refused["cpk"].is_null());
        assert_eq!(refused["status"], "specification_changed");
        let later = chart(&changed, &baseline);
        assert_eq!(frozen["center"], later["center"]);
        assert_eq!(frozen["ucl"], later["ucl"]);
        assert_eq!(frozen["lcl"], later["lcl"]);
        baseline[1].characteristic = "length".into();
        let chars = capability_from(&changed, &baseline, Some(&json!({})));
        assert_eq!(chars["status"], "mixed_characteristics");
    }

    fn point(minute: u64, value: f64, subgroup: Option<u64>) -> Point {
        Point {
            minute,
            sample_id: format!("S{minute}"),
            subgroup,
            characteristic: "diameter".into(),
            value,
            unit: Some("mm".into()),
            spec_revision: Some(1),
            lower: Some(0.0),
            upper: Some(30.0),
        }
    }

    fn inspection(
        minute: u64,
        work_order: &str,
        quantity: u64,
        result: &str,
        defects: usize,
    ) -> Event {
        let failed: Vec<&str> = ["diameter", "height", "width"]
            .into_iter()
            .take(defects)
            .collect();
        Event {
            cursor: minute as usize,
            minute,
            kind: crate::quality_facts::INSPECTION.into(),
            payload: json!({
                "work_order": work_order,
                "inspection_id": format!("I{minute}"),
                "quantity": quantity,
                "result": result,
                "failed_characteristics": failed,
                "stage": "first"
            }),
        }
    }

    fn spc_selection() -> Selection {
        Selection {
            attribute_offset: None,
            from_minute: Some(1),
            to_minute: Some(4),
            baseline_from_minute: Some(1),
            baseline_to_minute: Some(4),
            before_from_minute: None,
            before_to_minute: None,
            after_from_minute: None,
            after_to_minute: None,
            characteristic: None,
            operation: None,
            equipment_id: None,
            work_order: None,
            unit: None,
        }
    }

    #[test]
    fn attribute_pages_preserve_full_limits_and_aligned_samples() {
        let events: Vec<_> = (1..=25)
            .map(|i| {
                inspection(
                    i,
                    &format!("WO-{i}"),
                    10,
                    if i == 25 { "fail" } else { "pass" },
                    0,
                )
            })
            .collect();
        let mut selection = spc_selection();
        let first = attribute_chart(&events, 1, 26, 1, 26, &selection);
        assert_eq!(first["point_count"], 25);
        assert_eq!(first["next_attribute_offset"], 24);
        selection.attribute_offset = Some(24);
        let last = attribute_chart(&events, 1, 26, 1, 26, &selection);
        assert!(last["next_attribute_offset"].is_null());
        assert_eq!(last["p"]["center"], 0.04);
        for kind in ["p", "u", "np", "c"] {
            assert_eq!(first[kind]["points"].as_array().unwrap().len(), 24);
            assert_eq!(last[kind]["points"][0]["minute"], 25);
            assert_eq!(first[kind]["center"], last[kind]["center"]);
        }
    }

    #[test]
    fn variable_sample_attribute_limits_match_independent_points() {
        let events = vec![
            inspection(1, "WO-1", 10, "pass", 0),
            inspection(2, "WO-2", 20, "fail", 2),
            inspection(3, "WO-3", 5, "fail", 3),
        ];
        let chart = attribute_chart(&events, 1, 4, 1, 4, &spc_selection());
        let p_bar = 25.0 / 35.0;
        let u_bar = 5.0 / 35.0;
        assert!((chart["p"]["center"].as_f64().unwrap() - p_bar).abs() < 1e-12);
        assert!((chart["u"]["center"].as_f64().unwrap() - u_bar).abs() < 1e-12);
        let samples = [
            (10_u64, 0.0, 0.0),
            (20, 1.0, 2.0 / 20.0),
            (5, 1.0, 3.0 / 5.0),
        ];
        for (index, (inspected, p_value, u_value)) in samples.into_iter().enumerate() {
            let p_point = &chart["p"]["points"][index];
            let p_sigma = (p_bar * (1.0 - p_bar) / inspected as f64).sqrt();
            let p_lcl = (p_bar - 3.0 * p_sigma).max(0.0);
            let p_ucl = p_bar + 3.0 * p_sigma;
            assert_eq!(p_point["inspected"], inspected);
            assert_eq!(p_point["value"], p_value);
            assert!((p_point["lcl"].as_f64().unwrap() - p_lcl).abs() < 1e-12);
            assert!((p_point["ucl"].as_f64().unwrap() - p_ucl).abs() < 1e-12);
            assert_eq!(p_point["beyond_limit"], p_value > p_ucl || p_value < p_lcl);
            let u_point = &chart["u"]["points"][index];
            let u_sigma = (u_bar / inspected as f64).sqrt();
            let u_lcl = (u_bar - 3.0 * u_sigma).max(0.0);
            let u_ucl = u_bar + 3.0 * u_sigma;
            assert_eq!(u_point["inspected"], inspected);
            assert!((u_point["value"].as_f64().unwrap() - u_value).abs() < 1e-12);
            assert!((u_point["lcl"].as_f64().unwrap() - u_lcl).abs() < 1e-12);
            assert!((u_point["ucl"].as_f64().unwrap() - u_ucl).abs() < 1e-12);
            assert_eq!(u_point["beyond_limit"], u_value > u_ucl || u_value < u_lcl);
            assert_eq!(chart["np"]["points"][index]["lcl"], Value::Null);
            assert_eq!(chart["c"]["points"][index]["ucl"], Value::Null);
            assert_eq!(chart["np"]["points"][index]["beyond_limit"], Value::Null);
            assert_eq!(chart["c"]["points"][index]["beyond_limit"], Value::Null);
        }
        assert_eq!(chart["np"]["center"], Value::Null);
        assert_eq!(chart["c"]["ucl"], Value::Null);
        assert!(
            chart["limitations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == "variable_sample_size")
        );
    }

    #[test]
    fn frozen_attribute_baseline_does_not_follow_monitor_window() {
        let events = vec![
            inspection(1, "WO-1", 10, "pass", 0),
            inspection(2, "WO-2", 10, "fail", 1),
            inspection(3, "WO-3", 10, "fail", 2),
            inspection(8, "WO-8", 10, "fail", 3),
        ];
        let mut selection = spc_selection();
        selection.baseline_from_minute = Some(1);
        selection.baseline_to_minute = Some(4);
        let frozen = attribute_chart(&events, 8, 9, 1, 4, &selection);
        let later = attribute_chart(&events, 8, 9, 1, 4, &selection);
        let p_bar = 20.0 / 30.0;
        assert!((frozen["p"]["center"].as_f64().unwrap() - p_bar).abs() < 1e-12);
        assert_eq!(frozen["p"]["center"], later["p"]["center"]);
        assert!((frozen["np"]["center"].as_f64().unwrap() - 10.0 * p_bar).abs() < 1e-12);
        let sigma = (p_bar * (1.0 - p_bar) / 10.0).sqrt();
        let ucl = p_bar + 3.0 * sigma;
        assert_eq!(frozen["p"]["points"][0]["beyond_limit"], 1.0 > ucl);
        let monitor_only = attribute_chart(&events, 8, 9, 8, 9, &selection);
        assert_eq!(monitor_only["p"]["center"], 1.0);
        assert_ne!(monitor_only["p"]["center"], frozen["p"]["center"]);
    }
}
