//! Frozen process sampling, alarm boundaries and meter integration.

use std::collections::BTreeMap;

use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_POINTS: usize = 32;
const WATT_MINUTES_PER_KWH: i64 = 60_000;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub interval_minutes: u64,
    pub points: Vec<Point>,
    #[serde(default)]
    pub meters: Vec<Meter>,
    #[serde(default)]
    pub interventions: Vec<Intervention>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Point {
    pub id: String,
    pub equipment_id: String,
    pub unit: String,
    pub running_kw: f64,
    pub idle_kw: f64,
    pub fault_kw: f64,
    pub high_limit: f64,
    pub hysteresis: f64,
    /// Opt-in synthetic diameter response at machining completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diameter_shift_um: Option<u8>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Meter {
    pub id: String,
    pub point_id: String,
    pub parent: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intervention {
    pub minute: u64,
    pub kind: String,
    pub value: Option<f64>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct PointState {
    last_value: Option<f64>,
    sequence: u64,
    alarm_open: bool,
    alarm_opens: u64,
    alarm_closes: u64,
    over_limit_minutes: u64,
    missing_minutes: u64,
    peak: Option<f64>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct MeterState {
    consumed_watt_minutes: i64,
    register_watt_minutes: i64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Store {
    points: BTreeMap<String, PointState>,
    meters: BTreeMap<String, MeterState>,
}

impl Config {
    pub(crate) fn inspection_point(&self) -> Option<&Point> {
        self.points.iter().find(|p| p.diameter_shift_um.is_some())
    }

    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.points
                .iter()
                .filter(|p| p.diameter_shift_um.is_some())
                .count()
                <= 1
                && self.points.iter().all(|p| p.diameter_shift_um != Some(0)),
            "at most one process point may specify a positive diameter_shift_um"
        );
        anyhow::ensure!(
            self.interval_minutes > 0 && self.interval_minutes <= 60,
            "invalid sampling interval"
        );
        anyhow::ensure!(
            !self.points.is_empty() && self.points.len() <= MAX_POINTS,
            "invalid sampling points"
        );
        let mut ids = std::collections::BTreeSet::new();
        for point in &self.points {
            anyhow::ensure!(
                identifier(&point.id)
                    && identifier(&point.equipment_id)
                    && !point.unit.is_empty()
                    && point.unit.len() <= 16
                    && point.running_kw.is_finite()
                    && point.idle_kw.is_finite()
                    && point.fault_kw.is_finite()
                    && point.high_limit.is_finite()
                    && point.hysteresis.is_finite()
                    && point.hysteresis >= 0.0
                    && ids.insert(point.id.as_str()),
                "invalid sampling point"
            );
        }
        let mut meters = std::collections::BTreeSet::new();
        for meter in &self.meters {
            anyhow::ensure!(
                identifier(&meter.id)
                    && ids.contains(meter.point_id.as_str())
                    && meters.insert(meter.id.as_str())
                    && meter
                        .parent
                        .as_deref()
                        .is_none_or(|parent| parent != meter.id),
                "invalid meter"
            );
        }
        for meter in &self.meters {
            if let Some(parent) = meter.parent.as_deref() {
                anyhow::ensure!(meters.contains(parent), "unknown parent meter");
            }
        }
        let parents: std::collections::BTreeMap<_, _> = self
            .meters
            .iter()
            .filter_map(|m| Some((m.id.as_str(), m.parent.as_deref()?)))
            .collect();
        let mut checked = std::collections::BTreeSet::new();
        for &id in parents.keys() {
            let mut path = std::collections::BTreeSet::new();
            let mut current = id;
            while let Some(&parent) = parents.get(current) {
                if checked.contains(current) {
                    break;
                }
                anyhow::ensure!(path.insert(current), "cyclic meter hierarchy");
                current = parent;
            }
            checked.extend(path);
        }
        let mut minutes = std::collections::BTreeSet::new();
        for intervention in &self.interventions {
            anyhow::ensure!(
                intervention.minute > 0
                    && intervention.minute % self.interval_minutes == 0
                    && minutes.insert(intervention.minute)
                    && matches!(
                        intervention.kind.as_str(),
                        "missing" | "spike" | "reset" | "repair"
                    )
                    && intervention.value.is_none_or(|value| value.is_finite()),
                "invalid sampling intervention"
            );
        }
        Ok(())
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn ensure(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS process_sampling_state (
             run TEXT PRIMARY KEY, state TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS process_sample_buckets (
             run TEXT NOT NULL, point_id TEXT NOT NULL, minute INTEGER NOT NULL,
             value REAL, quality TEXT NOT NULL, peak REAL, activity TEXT,
             PRIMARY KEY (run, point_id, minute)
         );
         CREATE TABLE IF NOT EXISTS process_alarm_events (
             run TEXT NOT NULL, point_id TEXT NOT NULL, minute INTEGER NOT NULL,
             kind TEXT NOT NULL, PRIMARY KEY (run, point_id, minute, kind)
         );
         CREATE TABLE IF NOT EXISTS process_meter_minutes (
             run TEXT NOT NULL, meter_id TEXT NOT NULL, minute INTEGER NOT NULL,
             consumed_watt_minutes INTEGER NOT NULL,
             register_watt_minutes INTEGER NOT NULL,
             PRIMARY KEY (run, meter_id, minute)
         );",
    )?;
    let mut columns = tx.prepare("PRAGMA table_info(process_sample_buckets)")?;
    let names = columns
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !names.iter().any(|name| name == "activity") {
        tx.execute(
            "ALTER TABLE process_sample_buckets ADD COLUMN activity TEXT",
            [],
        )?;
    }
    Ok(())
}

impl Point {
    pub(crate) fn inspection_shift(
        &self,
        tx: &Transaction<'_>,
        run: &str,
        minute: i64,
    ) -> rusqlite::Result<u8> {
        // Only the committed bucket at completion counts. Never substitute the
        // latest reading or carry an alarm across a gap.
        let high: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM process_sample_buckets
              WHERE run=?1 AND point_id=?2 AND minute=?3 AND quality='good' AND value>=?4)",
            params![run, self.id, minute, self.high_limit],
            |row| row.get(0),
        )?;
        Ok(if high {
            self.diameter_shift_um.unwrap_or_default()
        } else {
            0
        })
    }
}

pub(crate) fn project(
    tx: &Transaction<'_>,
    run: &str,
    config: &Config,
    minute: u64,
    activity: Option<&BTreeMap<String, &'static str>>,
) -> anyhow::Result<()> {
    if minute == 0 || minute % config.interval_minutes != 0 {
        return Ok(());
    }
    ensure(tx)?;
    let mut store = load(tx, run)?;
    for point in &config.points {
        let state = store.points.entry(point.id.clone()).or_default();
        let intervention = config
            .interventions
            .iter()
            .find(|item| item.minute == minute);
        let missing = intervention.is_some_and(|item| item.kind == "missing");
        let label = activity.and_then(|map| map.get(point.equipment_id.as_str()).copied());
        let value = if missing {
            None
        } else if intervention.is_some_and(|item| item.kind == "spike") {
            intervention
                .and_then(|item| item.value)
                .or(Some(point.high_limit + 1.0))
        } else if intervention.is_some_and(|item| item.kind == "repair") {
            Some(point.fault_kw)
        } else {
            Some(match label {
                Some("fault" | "repair" | "planned_stop") => point.fault_kw,
                Some("idle" | "waiting_material" | "blocked" | "changeover") => point.idle_kw,
                _ => point.running_kw,
            })
        };
        state.sequence += 1;
        if let Some(value) = value {
            state.last_value = Some(value);
            state.peak = Some(state.peak.map_or(value, |peak| peak.max(value)));
            let was_open = state.alarm_open;
            if !was_open && value >= point.high_limit {
                state.alarm_open = true;
                state.alarm_opens += 1;
                tx.execute(
                    "INSERT OR IGNORE INTO process_alarm_events VALUES (?1,?2,?3,'opened')",
                    params![run, point.id, minute as i64],
                )?;
            } else if was_open && value <= point.high_limit - point.hysteresis {
                state.alarm_open = false;
                state.alarm_closes += 1;
                tx.execute(
                    "INSERT OR IGNORE INTO process_alarm_events VALUES (?1,?2,?3,'closed')",
                    params![run, point.id, minute as i64],
                )?;
            }
            if state.alarm_open {
                state.over_limit_minutes += config.interval_minutes;
            }
        } else {
            state.missing_minutes += config.interval_minutes;
        }
        tx.execute(
            "INSERT OR REPLACE INTO process_sample_buckets
             (run, point_id, minute, value, quality, peak, activity)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                run,
                point.id,
                minute as i64,
                value,
                if missing { "missing" } else { "good" },
                value,
                label
            ],
        )?;
        let delta = value
            .map(|kw| (kw * 1000.0 * config.interval_minutes as f64).round() as i64)
            .unwrap_or(0);
        for meter in config
            .meters
            .iter()
            .filter(|meter| meter.point_id == point.id)
        {
            let meter_state = store.meters.entry(meter.id.clone()).or_default();
            if intervention.is_some_and(|item| item.kind == "reset") {
                meter_state.register_watt_minutes = 0;
            } else if delta > 0 {
                meter_state.register_watt_minutes += delta;
            }
            if delta > 0 {
                meter_state.consumed_watt_minutes += delta;
            }
            tx.execute(
                "INSERT OR REPLACE INTO process_meter_minutes VALUES (?1,?2,?3,?4,?5)",
                params![
                    run,
                    meter.id,
                    minute as i64,
                    meter_state.consumed_watt_minutes,
                    meter_state.register_watt_minutes
                ],
            )?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO process_sampling_state VALUES (?1,?2)",
        params![run, serde_json::to_string(&store)?],
    )?;
    Ok(())
}

fn load(tx: &Transaction<'_>, run: &str) -> anyhow::Result<Store> {
    let stored: Option<String> = tx
        .query_row(
            "SELECT state FROM process_sampling_state WHERE run=?1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    match stored {
        Some(text) => Ok(serde_json::from_str(&text)?),
        None => Ok(Store::default()),
    }
}

pub(crate) fn summary(
    tx: &Transaction<'_>,
    run: &str,
    config: &Config,
    good_pieces: Option<i64>,
) -> anyhow::Result<Value> {
    ensure(tx)?;
    let store = load(tx, run)?;
    let roots: Vec<_> = config
        .meters
        .iter()
        .filter(|meter| meter.parent.is_none())
        .collect();
    let consumed: i64 = roots
        .iter()
        .map(|meter| {
            store
                .meters
                .get(&meter.id)
                .map(|state| state.consumed_watt_minutes)
                .unwrap_or(0)
        })
        .sum();
    let child_consumed: i64 = config
        .meters
        .iter()
        .filter(|meter| meter.parent.is_some())
        .map(|meter| {
            store
                .meters
                .get(&meter.id)
                .map(|state| state.consumed_watt_minutes)
                .unwrap_or(0)
        })
        .sum();
    let energy_kwh = consumed as f64 / WATT_MINUTES_PER_KWH as f64;
    let intensity = good_pieces.and_then(|count| intensity(energy_kwh, count));
    let buckets: i64 = tx.query_row(
        "SELECT COUNT(*) FROM process_sample_buckets WHERE run=?1",
        [run],
        |row| row.get(0),
    )?;
    Ok(json!({
        "interval_minutes": config.interval_minutes,
        "point_limit": MAX_POINTS,
        "point_count": config.points.len(),
        "bucket_count": buckets,
        "energy_kwh": energy_kwh,
        "unallocated_child_kwh": child_consumed as f64 / WATT_MINUTES_PER_KWH as f64,
        "good_pieces": good_pieces,
        "kwh_per_good_piece": intensity,
        "points": store.points.iter().map(|(id, state)| json!({
            "point_id": id,
            "last_value": state.last_value,
            "sequence": state.sequence,
            "alarm_open": state.alarm_open,
            "alarm_opens": state.alarm_opens,
            "alarm_closes": state.alarm_closes,
            "over_limit_minutes": state.over_limit_minutes,
            "missing_minutes": state.missing_minutes,
            "peak": state.peak
        })).collect::<Vec<_>>(),
        "meters": store.meters.iter().map(|(id, state)| json!({
            "meter_id": id,
            "consumed_kwh": state.consumed_watt_minutes as f64 / WATT_MINUTES_PER_KWH as f64,
            "register_kwh": state.register_watt_minutes as f64 / WATT_MINUTES_PER_KWH as f64
        })).collect::<Vec<_>>()
    }))
}

pub(crate) fn intensity(energy_kwh: f64, good_pieces: i64) -> Option<f64> {
    (good_pieces > 0).then_some(energy_kwh / good_pieces as f64)
}

use rusqlite::OptionalExtension;

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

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
            meters: vec![
                Meter {
                    id: "M-MAIN".into(),
                    point_id: "LOAD".into(),
                    parent: None,
                },
                Meter {
                    id: "M-SUB".into(),
                    point_id: "LOAD".into(),
                    parent: Some("M-MAIN".into()),
                },
            ],
            interventions: vec![
                Intervention {
                    minute: 30,
                    kind: "spike".into(),
                    value: Some(95.0),
                },
                Intervention {
                    minute: 31,
                    kind: "missing".into(),
                    value: None,
                },
                Intervention {
                    minute: 40,
                    kind: "reset".into(),
                    value: None,
                },
            ],
        }
    }

    #[test]
    fn inspection_exposure_is_exact_and_scoped() {
        let mut config = config();
        config.points[0].diameter_shift_um = Some(0);
        assert!(config.validate().is_err());
        config.points[0].diameter_shift_um = Some(30);
        config.validate().unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        let tx = conn.transaction().unwrap();
        for minute in 1..=31 {
            project(&tx, "a", &config, minute, None).unwrap();
        }
        let point = config.inspection_point().unwrap();
        for (run, at, expected) in [("a", 29, 0), ("a", 30, 30), ("a", 31, 0), ("b", 30, 0)] {
            assert_eq!(point.inspection_shift(&tx, run, at).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_cyclic_meters_and_unreachable_interventions() {
        let mut c = config();
        assert!(c.validate().is_ok());
        c.meters[0].parent = Some("M-SUB".into());
        assert!(c.validate().is_err());
        let mut c = config();
        c.interval_minutes = 5;
        assert!(c.validate().is_err());
        c.interventions[1].minute = 30;
        assert!(c.validate().is_err());
        c.interventions[1].minute = 35;
        assert!(c.validate().is_ok());
    }

    fn advance(tx: &Transaction<'_>, from: u64, to: u64) {
        let config = config();
        for minute in from..=to {
            project(tx, "RUN", &config, minute, None).unwrap();
        }
    }

    #[test]
    fn constant_sixty_kw_for_two_hours_is_one_hundred_twenty_kwh() {
        let mut conn = Connection::open_in_memory().unwrap();
        let tx = conn.transaction().unwrap();
        let mut plain = config();
        plain.interventions.clear();
        for minute in 1..=120 {
            project(&tx, "RUN", &plain, minute, None).unwrap();
        }
        let summary = summary(&tx, "RUN", &plain, Some(60)).unwrap();
        assert_eq!(summary["energy_kwh"], 120.0);
        assert_eq!(summary["kwh_per_good_piece"], 2.0);
        assert_eq!(intensity(120.0, 0), None);
        assert_eq!(summary["meters"].as_array().unwrap().len(), 2);
        let main = summary["meters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|meter| meter["meter_id"] == "M-MAIN")
            .unwrap();
        let sub = summary["meters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|meter| meter["meter_id"] == "M-SUB")
            .unwrap();
        assert_eq!(main["consumed_kwh"], sub["consumed_kwh"]);
        assert_eq!(summary["energy_kwh"], main["consumed_kwh"]);
    }

    #[test]
    fn gaps_peaks_resets_and_alarms_stay_bounded() {
        let mut conn = Connection::open_in_memory().unwrap();
        let tx = conn.transaction().unwrap();
        advance(&tx, 1, 45);
        let summary = summary(&tx, "RUN", &config(), Some(0)).unwrap();
        assert!(summary["kwh_per_good_piece"].is_null());
        let point = &summary["points"][0];
        assert_eq!(point["peak"], 95.0);
        assert_eq!(point["missing_minutes"], 1);
        assert_eq!(point["alarm_opens"], 1);
        assert_eq!(point["alarm_closes"], 1);
        assert_eq!(point["alarm_open"], false);
        let main = summary["meters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|meter| meter["meter_id"] == "M-MAIN")
            .unwrap();
        assert!(main["register_kwh"].as_f64().unwrap() >= 0.0);
        assert!(main["consumed_kwh"].as_f64().unwrap() > main["register_kwh"].as_f64().unwrap());
    }

    #[test]
    fn split_advance_matches_continuous_accumulation() {
        let mut continuous = Connection::open_in_memory().unwrap();
        let tx = continuous.transaction().unwrap();
        let mut plain = config();
        plain.interventions.clear();
        for minute in 1..=120 {
            project(&tx, "RUN", &plain, minute, None).unwrap();
        }
        let whole = summary(&tx, "RUN", &plain, Some(60)).unwrap();
        tx.commit().unwrap();

        let mut split = Connection::open_in_memory().unwrap();
        let tx = split.transaction().unwrap();
        for minute in 1..=60 {
            project(&tx, "RUN", &plain, minute, None).unwrap();
        }
        tx.commit().unwrap();
        let tx = split.transaction().unwrap();
        for minute in 61..=120 {
            project(&tx, "RUN", &plain, minute, None).unwrap();
        }
        let parts = summary(&tx, "RUN", &plain, Some(60)).unwrap();
        assert_eq!(whole["energy_kwh"], parts["energy_kwh"]);
        assert_eq!(whole["bucket_count"], parts["bucket_count"]);
        assert_eq!(
            whole["points"][0]["sequence"],
            parts["points"][0]["sequence"]
        );
    }

    #[test]
    fn equipment_activity_selects_running_idle_and_fault_load() {
        let mut conn = Connection::open_in_memory().unwrap();
        let tx = conn.transaction().unwrap();
        let mut plain = config();
        plain.interventions.clear();
        let mut running = BTreeMap::new();
        running.insert("VMC-01".into(), "running");
        let mut idle = BTreeMap::new();
        idle.insert("VMC-01".into(), "idle");
        let mut fault = BTreeMap::new();
        fault.insert("VMC-01".into(), "fault");
        project(&tx, "RUN", &plain, 1, Some(&running)).unwrap();
        project(&tx, "RUN", &plain, 2, Some(&idle)).unwrap();
        project(&tx, "RUN", &plain, 3, Some(&fault)).unwrap();
        let values: Vec<(i64, Option<f64>, Option<String>)> = tx
            .prepare(
                "SELECT minute, value, activity FROM process_sample_buckets
                 WHERE run='RUN' ORDER BY minute",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        assert_eq!(
            values,
            vec![
                (1, Some(60.0), Some("running".into())),
                (2, Some(5.0), Some("idle".into())),
                (3, Some(0.0), Some("fault".into())),
            ]
        );
        let summary = summary(&tx, "RUN", &plain, Some(0)).unwrap();
        assert_eq!(summary["energy_kwh"], 65.0 / 60.0);
    }
}
