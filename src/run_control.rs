//! Trusted run pace / follow scheduling above DES `advance_to`.
//! Reads, wall-clock, and playback never commit facts; only DES does.

use std::{collections::BTreeMap, sync::OnceLock};

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn controller_instance() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(|| format!("{}:{}", std::process::id(), Utc::now().to_rfc3339()))
}

#[derive(Debug)]
pub(crate) enum ControlError {
    Invalid(&'static str),
    Code(&'static str, &'static str),
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scenario_run_control (
    run TEXT PRIMARY KEY,
    status_version INTEGER NOT NULL,
    state TEXT NOT NULL,
    updated_mono_ms INTEGER,
    updated_at_utc TEXT
);
CREATE TABLE IF NOT EXISTS scenario_run_control_audit (
    run TEXT NOT NULL,
    seq INTEGER NOT NULL,
    event TEXT NOT NULL,
    PRIMARY KEY (run, seq)
);";

pub(crate) const STATUS_VERSION: u64 = 1;
const DEFAULT_TICK_BUDGET: u64 = 1;
const MAX_TICK_BUDGET: u64 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    Independent,
    Pace,
    Follow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PaceSegment {
    pub minute_base: u64,
    pub mono_start_ms: u64,
    pub rate: f64,
    pub paused: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct FollowState {
    pub utc_anchor: String,
    pub safety_margin_seconds: u64,
    pub required_sources: Vec<String>,
    #[serde(default)]
    pub watermarks: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_cutoff_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_lag_seconds: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ControlState {
    pub mode: Mode,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    controller_instance: Option<String>,
    #[serde(default)]
    follow_watermark_high_water: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace: Option<PaceSegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<FollowState>,
    /// High-water scheduled target; never decreases on skew/restart by default.
    pub target_minute: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub historical_playback_minute: Option<u64>,
    pub connection_health: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_freshness: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_mono_ms: Option<u64>,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            mode: Mode::Independent,
            revision: 0,
            controller_instance: None,
            follow_watermark_high_water: BTreeMap::new(),
            pace: None,
            follow: None,
            target_minute: 0,
            historical_playback_minute: None,
            connection_health: "ok".into(),
            business_freshness: None,
            last_mono_ms: None,
        }
    }
}

/// Target minute = m₀ + floor((s − s₀) × rate / 60). Pause holds m₀.
pub(crate) fn paced_target_minute(segment: &PaceSegment, mono_now_ms: u64) -> u64 {
    if segment.paused {
        return segment.minute_base;
    }
    if mono_now_ms < segment.mono_start_ms {
        return segment.minute_base;
    }
    let elapsed_secs = (mono_now_ms - segment.mono_start_ms) as f64 / 1000.0;
    let advanced = (elapsed_secs * segment.rate / 60.0).floor();
    if !advanced.is_finite() || advanced <= 0.0 {
        return segment.minute_base;
    }
    segment
        .minute_base
        .saturating_add(advanced.min(u64::MAX as f64) as u64)
}

/// Safe cutoff = min(host_utc − margin, all required watermarks).
pub(crate) fn follow_safe_cutoff(
    host_utc: DateTime<Utc>,
    safety_margin_seconds: u64,
    required_sources: &[String],
    watermarks: &BTreeMap<String, String>,
) -> Result<DateTime<Utc>, &'static str> {
    for source in required_sources {
        if !watermarks.contains_key(source) {
            return Err("missing_watermark");
        }
    }
    let margin = i64::try_from(safety_margin_seconds)
        .ok()
        .and_then(chrono::TimeDelta::try_seconds)
        .ok_or("invalid_margin")?;
    let mut cutoff = host_utc
        .checked_sub_signed(margin)
        .ok_or("invalid_host_utc")?;
    for source in required_sources {
        let raw = watermarks.get(source).expect("checked");
        let mark = parse_utc(raw).ok_or("invalid_watermark")?;
        if mark < cutoff {
            cutoff = mark;
        }
    }
    Ok(cutoff)
}

pub(crate) fn minutes_from_anchor(
    anchor: DateTime<Utc>,
    cutoff: DateTime<Utc>,
) -> Result<u64, &'static str> {
    if cutoff < anchor {
        return Err("before_start");
    }
    let secs = cutoff.signed_duration_since(anchor).num_seconds();
    if secs < 0 {
        return Err("before_start");
    }
    Ok((secs as u64) / 60)
}

fn parse_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Project only the scheduled minute from the same snapshot as the business read.
/// Never publish the controller, its source watermarks, or its audit log.
pub(crate) fn project_target(
    tx: &Transaction<'_>,
    run: &str,
    view: &mut Value,
) -> anyhow::Result<()> {
    let state = load(tx, run)?;
    if state.mode != Mode::Independent {
        view["target_minute"] = state.target_minute.into();
    }
    Ok(())
}

pub(crate) fn load(tx: &Transaction<'_>, run: &str) -> anyhow::Result<ControlState> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT state FROM scenario_run_control WHERE run=?1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw
        .map(|text| serde_json::from_str(&text))
        .transpose()?
        .unwrap_or_default())
}

pub(crate) fn store(
    tx: &Transaction<'_>,
    run: &str,
    state: &mut ControlState,
    mono_now_ms: Option<u64>,
    host_utc: Option<&str>,
) -> anyhow::Result<()> {
    state.revision = state
        .revision
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("run control revision exhausted"))?;
    tx.execute(
        "INSERT INTO scenario_run_control (run,status_version,state,updated_mono_ms,updated_at_utc)
         VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(run) DO UPDATE SET
           status_version=excluded.status_version,
           state=excluded.state,
           updated_mono_ms=excluded.updated_mono_ms,
           updated_at_utc=excluded.updated_at_utc",
        params![
            run,
            STATUS_VERSION as i64,
            serde_json::to_string(state)?,
            mono_now_ms.map(|v| v as i64),
            host_utc,
        ],
    )?;
    Ok(())
}

pub(crate) fn append_audit(tx: &Transaction<'_>, run: &str, event: Value) -> anyhow::Result<i64> {
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq),0)+1 FROM scenario_run_control_audit WHERE run=?1",
        [run],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO scenario_run_control_audit (run,seq,event) VALUES (?1,?2,?3)",
        params![run, seq, event.to_string()],
    )?;
    Ok(seq)
}

pub(crate) fn audit_page(
    tx: &Transaction<'_>,
    run: &str,
    limit: usize,
) -> anyhow::Result<Vec<Value>> {
    let mut stmt = tx.prepare(
        "SELECT seq,event FROM scenario_run_control_audit WHERE run=?1 ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![run, limit as i64], |row| {
        let seq: i64 = row.get(0)?;
        let event: String = row.get(1)?;
        Ok((seq, event))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (seq, event) = row?;
        let mut value: Value = serde_json::from_str(&event)?;
        value["seq"] = seq.into();
        out.push(value);
    }
    out.reverse();
    Ok(out)
}

impl ControlState {
    pub(crate) fn status_view(
        &self,
        run: &str,
        committed_minute: u64,
        audit: Option<Vec<Value>>,
    ) -> Value {
        let mut body = json!({
            "ok": true,
            "protocol_version": STATUS_VERSION,
            "run_id": run,
            "mode": self.mode,
            "committed_minute": committed_minute,
            "target_minute": self.target_minute,
            "historical_playback_minute": self.historical_playback_minute,
            "connection_health": self.connection_health,
            "business_freshness": self.business_freshness,
            "control": {
                "pace": self.pace,
                "follow": self.follow,
            },
            "follow_lag_seconds": self.follow.as_ref().and_then(|f| f.follow_lag_seconds),
        });
        if let Some(audit) = audit {
            body["audit"] = audit.into();
        }
        body
    }

    fn raise_target(&mut self, candidate: u64) {
        if candidate > self.target_minute {
            self.target_minute = candidate;
        }
    }

    pub(crate) fn apply_pace(
        &mut self,
        mono_now_ms: u64,
        rate: f64,
        paused: bool,
        committed_minute: u64,
    ) -> Result<(), ControlError> {
        if !(rate.is_finite() && rate > 0.0 && rate <= 10_000.0) {
            return Err(ControlError::Invalid("rate"));
        }
        let prior_target = self
            .pace
            .as_ref()
            .filter(|_| self.valid_clock(mono_now_ms))
            .map(|pace| paced_target_minute(pace, mono_now_ms));
        let base = prior_target
            .unwrap_or(committed_minute)
            .max(committed_minute);
        self.mode = Mode::Pace;
        self.pace = Some(PaceSegment {
            minute_base: base,
            mono_start_ms: mono_now_ms,
            rate,
            paused,
        });
        self.raise_target(base);
        self.follow = None;
        self.follow_watermark_high_water.clear();
        self.arm(mono_now_ms);
        Ok(())
    }

    pub(crate) fn clear_to_independent(&mut self, mono_now_ms: u64) {
        self.mode = Mode::Independent;
        self.pace = None;
        self.follow = None;
        self.follow_watermark_high_water.clear();
        self.arm(mono_now_ms);
    }

    fn arm(&mut self, mono_now_ms: u64) {
        self.controller_instance = Some(controller_instance().to_owned());
        self.last_mono_ms = Some(mono_now_ms);
        self.connection_health = "ok".into();
        self.business_freshness = None;
    }

    fn valid_clock(&self, mono_now_ms: u64) -> bool {
        self.controller_instance.as_deref() == Some(controller_instance())
            && self.last_mono_ms.is_some_and(|last| mono_now_ms >= last)
    }

    pub(crate) fn apply_follow(
        &mut self,
        mono_now_ms: u64,
        utc_anchor: &str,
        safety_margin_seconds: u64,
        required_sources: Vec<String>,
        watermarks: BTreeMap<String, String>,
        host_utc: Option<&str>,
        late_correction: Option<&Value>,
    ) -> Result<Vec<Value>, ControlError> {
        if parse_utc(utc_anchor).is_none() {
            return Err(ControlError::Invalid("utc_anchor"));
        }
        if required_sources.is_empty() {
            return Err(ControlError::Invalid("required_sources"));
        }
        for source in &required_sources {
            if source.is_empty() || source.len() > 64 {
                return Err(ControlError::Invalid("required_sources"));
            }
        }
        for (source, mark) in &watermarks {
            if parse_utc(mark).is_none() {
                return Err(ControlError::Invalid("watermarks"));
            }
            if source.is_empty() {
                return Err(ControlError::Invalid("watermarks"));
            }
        }

        let mut audit = Vec::new();
        if let Some(correction) = late_correction {
            let action = correction
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("correction");
            if action != "correction" && action != "branch" {
                return Err(ControlError::Invalid("late_correction"));
            }
            audit.push(json!({
                "kind": "late_data",
                "action": action,
                "source": correction.get("source"),
                "previous": correction.get("previous"),
                "observed": correction.get("observed"),
                "note": "original run facts are not rewritten",
            }));
        }
        for source in &required_sources {
            let Some(mark) = watermarks.get(source) else {
                continue;
            };
            if let Some(old) = self.follow_watermark_high_water.get(source)
                && parse_utc(mark) < parse_utc(old)
            {
                audit.push(json!({
                    "kind": "watermark_rewound",
                    "source": source,
                    "previous": old,
                    "observed": mark,
                }));
            } else {
                self.follow_watermark_high_water
                    .insert(source.clone(), mark.clone());
            }
        }

        let mut follow = FollowState {
            utc_anchor: utc_anchor.into(),
            safety_margin_seconds,
            required_sources,
            watermarks,
            wait_reason: None,
            safe_cutoff_utc: None,
            follow_lag_seconds: None,
        };
        self.arm(mono_now_ms);
        if let Some(host) = host_utc {
            self.refresh_follow(&mut follow, host)?;
        } else {
            follow.wait_reason = Some("host_utc_missing".into());
            self.connection_health = "waiting".into();
        }
        self.mode = Mode::Follow;
        self.pace = None;
        self.follow = Some(follow);
        Ok(audit)
    }

    fn refresh_follow(
        &mut self,
        follow: &mut FollowState,
        host_utc: &str,
    ) -> Result<Option<u64>, ControlError> {
        let host = parse_utc(host_utc).ok_or(ControlError::Invalid("host_utc"))?;
        let anchor = parse_utc(&follow.utc_anchor).ok_or(ControlError::Invalid("utc_anchor"))?;
        self.business_freshness = None;
        follow.safe_cutoff_utc = None;
        follow.follow_lag_seconds = None;

        let rewound = follow.required_sources.iter().any(|source| {
            follow
                .watermarks
                .get(source)
                .zip(self.follow_watermark_high_water.get(source))
                .is_some_and(|(now, high)| parse_utc(now) < parse_utc(high))
        });
        let safe_target = if rewound {
            Err("watermark_rewound")
        } else {
            follow_safe_cutoff(
                host,
                follow.safety_margin_seconds,
                &follow.required_sources,
                &follow.watermarks,
            )
            .and_then(|cutoff| minutes_from_anchor(anchor, cutoff).map(|target| (cutoff, target)))
        };
        match safe_target {
            Ok((cutoff, target)) => {
                let cutoff_time = cutoff.to_rfc3339();
                follow.wait_reason = None;
                follow.safe_cutoff_utc = Some(cutoff_time.clone());
                follow.follow_lag_seconds = Some(host.signed_duration_since(cutoff).num_seconds());
                self.raise_target(target);
                self.connection_health = "ok".into();
                self.business_freshness = Some(json!({
                    "kind": "follow_safe_cutoff",
                    "safe_cutoff_utc": cutoff_time,
                }));
                Ok(Some(target))
            }
            Err(reason) => {
                follow.wait_reason = Some(reason.into());
                self.connection_health = match reason {
                    "watermark_rewound" | "missing_watermark" | "before_start" => "waiting",
                    _ => "degraded",
                }
                .into();
                Ok(None)
            }
        }
    }

    /// Return the current advance ceiling separately from the reported high-water target.
    pub(crate) fn schedule_tick(
        &mut self,
        mono_now_ms: u64,
        host_utc: Option<&str>,
        committed_minute: u64,
    ) -> Result<Option<u64>, ControlError> {
        self.raise_target(committed_minute);
        if self.mode == Mode::Independent {
            return Ok(None);
        }
        if !self.valid_clock(mono_now_ms) {
            self.controller_instance = None;
            self.connection_health = "restart_guard".into();
            self.business_freshness = None;
            if let Some(follow) = &mut self.follow {
                follow.wait_reason = Some("restart_guard".into());
                follow.safe_cutoff_utc = None;
                follow.follow_lag_seconds = None;
            }
            return Ok(None);
        }
        self.last_mono_ms = Some(mono_now_ms);

        if let Some(segment) = &self.pace {
            if segment.paused {
                return Ok(None);
            }
            let candidate = paced_target_minute(segment, mono_now_ms);
            self.raise_target(candidate);
            return Ok(Some(candidate));
        }
        let mut follow = self
            .follow
            .take()
            .ok_or(ControlError::Code("FOLLOW_NOT_CONFIGURED", "run_id"))?;
        let ceiling = if let Some(host) = host_utc {
            self.refresh_follow(&mut follow, host)?
        } else {
            follow.wait_reason = Some("host_utc_missing".into());
            follow.safe_cutoff_utc = None;
            follow.follow_lag_seconds = None;
            self.business_freshness = None;
            self.connection_health = "waiting".into();
            None
        };
        self.follow = Some(follow);
        Ok(ceiling)
    }
}

pub(crate) fn tick_budget(args: &serde_json::Map<String, Value>) -> u64 {
    args.get("max_minutes")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TICK_BUDGET)
        .clamp(1, MAX_TICK_BUDGET)
}

pub(crate) fn parse_string_map(
    value: Option<&Value>,
) -> Result<BTreeMap<String, String>, ControlError> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let object = value
        .as_object()
        .ok_or(ControlError::Invalid("watermarks"))?;
    let mut out = BTreeMap::new();
    for (key, item) in object {
        let text = item.as_str().ok_or(ControlError::Invalid("watermarks"))?;
        out.insert(key.clone(), text.to_owned());
    }
    Ok(out)
}

pub(crate) fn parse_sources(value: &Value) -> Result<Vec<String>, ControlError> {
    let items = value
        .as_array()
        .ok_or(ControlError::Invalid("required_sources"))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .ok_or(ControlError::Invalid("required_sources"))?;
        out.push(text.to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pace_ten_x_for_120_seconds_adds_twenty_minutes() {
        let segment = PaceSegment {
            minute_base: 0,
            mono_start_ms: 0,
            rate: 10.0,
            paused: false,
        };
        assert_eq!(paced_target_minute(&segment, 120_000), 20);
    }

    #[test]
    fn pause_does_not_advance_target() {
        let segment = PaceSegment {
            minute_base: 7,
            mono_start_ms: 0,
            rate: 10.0,
            paused: true,
        };
        assert_eq!(paced_target_minute(&segment, 120_000), 7);
    }

    #[test]
    fn rate_change_is_continuous_from_new_baseline() {
        let first = PaceSegment {
            minute_base: 0,
            mono_start_ms: 0,
            rate: 10.0,
            paused: false,
        };
        let at_60s = paced_target_minute(&first, 60_000);
        assert_eq!(at_60s, 10);
        let second = PaceSegment {
            minute_base: at_60s,
            mono_start_ms: 60_000,
            rate: 5.0,
            paused: false,
        };
        // Another 60s at 5x → +5 minutes, continuous from 10.
        assert_eq!(paced_target_minute(&second, 120_000), 15);
    }

    #[test]
    fn mono_skew_does_not_move_below_baseline() {
        let segment = PaceSegment {
            minute_base: 12,
            mono_start_ms: 5_000,
            rate: 10.0,
            paused: false,
        };
        assert_eq!(paced_target_minute(&segment, 1_000), 12);
    }

    #[test]
    fn follow_floor_uses_lowest_complete_watermark() {
        let host = parse_utc("2026-01-01T12:00:00Z").unwrap();
        let sources = vec!["mes".into(), "odoo".into()];
        let marks = BTreeMap::from([
            ("mes".into(), "2026-01-01T11:50:00Z".into()),
            ("odoo".into(), "2026-01-01T11:40:00Z".into()),
        ]);
        // host-60s = 11:59:00, mes=11:50, odoo=11:40 → floor 11:40
        let cutoff = follow_safe_cutoff(host, 60, &sources, &marks).unwrap();
        assert_eq!(cutoff.to_rfc3339(), "2026-01-01T11:40:00+00:00");
        let anchor = parse_utc("2026-01-01T11:00:00Z").unwrap();
        assert_eq!(minutes_from_anchor(anchor, cutoff).unwrap(), 40);
    }

    #[test]
    fn follow_waits_when_watermark_missing() {
        let host = parse_utc("2026-01-01T12:00:00Z").unwrap();
        let sources = vec!["mes".into(), "odoo".into()];
        let marks = BTreeMap::from([("mes".into(), "2026-01-01T11:50:00Z".into())]);
        assert_eq!(
            follow_safe_cutoff(host, 60, &sources, &marks).unwrap_err(),
            "missing_watermark"
        );
    }

    #[test]
    fn schedule_tick_does_not_rewind_after_mono_restart() {
        let mut state = ControlState::default();
        state.apply_pace(0, 10.0, false, 0).unwrap();
        state.schedule_tick(120_000, None, 0).unwrap();
        assert_eq!(state.target_minute, 20);
        assert_eq!(state.schedule_tick(1_000, None, 5).unwrap(), None);
        assert_eq!(state.target_minute, 20);
        assert_eq!(state.connection_health, "restart_guard");
        assert_eq!(state.schedule_tick(2_000, None, 5).unwrap(), None);
        state.apply_pace(2_000, 10.0, false, 5).unwrap();
        assert_eq!(state.schedule_tick(2_000, None, 5).unwrap(), Some(5));
        assert_eq!(state.target_minute, 20);
    }

    #[test]
    fn rate_change_samples_previous_segment_between_ticks() {
        let mut state = ControlState::default();
        state.apply_pace(0, 10.0, false, 0).unwrap();
        state.apply_pace(60_000, 5.0, false, 0).unwrap();
        assert_eq!(state.schedule_tick(120_000, None, 0).unwrap(), Some(15));
        state.clear_to_independent(120_000);
        assert_eq!(state.schedule_tick(120_000, None, 0).unwrap(), None);
    }

    #[test]
    fn raise_target_never_decreases() {
        let mut state = ControlState {
            target_minute: 15,
            ..ControlState::default()
        };
        state.raise_target(10);
        assert_eq!(state.target_minute, 15);
        state.raise_target(18);
        assert_eq!(state.target_minute, 18);
    }
}
