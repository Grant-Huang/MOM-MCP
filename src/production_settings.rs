mod site_time;

use std::{ops::Range, path::PathBuf, time::Duration};

use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, Timelike, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    catalog::Action,
    settings::Site,
    settings_drafts::{Center, Shift, minute},
    settings_versions,
};

pub(crate) const DISPATCH_ERRORS: &[&str] = &["WORK_CENTER_UNAVAILABLE", "WORK_CENTER_OFF_SHIFT"];

pub(crate) fn dispatch_field(action: Action) -> Option<&'static str> {
    match action {
        Action::DispatchOperation | Action::ReassignOperation => Some("work_center"),
        Action::AssemblyDispatch => Some("cell"),
        _ => None,
    }
}

#[derive(clap::Args)]
pub(crate) struct ProductionArgs {
    /// Bind new scenario runs to this manufacturing site.
    #[arg(long, requires = "production_settings_db")]
    production_site: Option<Site>,
    /// Read published settings from this SQLite database.
    #[arg(long, requires = "production_site")]
    production_settings_db: Option<PathBuf>,
    /// Set the trusted UTC starting instant for simulated shifts (RFC 3339).
    #[arg(long, requires = "production_site")]
    production_start: Option<DateTime<Utc>>,
    /// Directory of site-approved compiled IANA rules (must contain tzdata.zi).
    #[arg(long, requires_all = ["production_site", "production_tzdb_version"])]
    production_tzdb_dir: Option<PathBuf>,
    /// Exact IANA release approved for the site.
    #[arg(long, requires = "production_tzdb_dir")]
    production_tzdb_version: Option<String>,
    /// Link a newly computed run to an existing run at the same site.
    #[arg(long, requires_all = ["production_start", "production_tzdb_version"])]
    production_derived_from: Option<String>,
}

impl ProductionArgs {
    pub(crate) fn source(self) -> Option<Source> {
        let (site, db) = self.production_site.zip(self.production_settings_db)?;
        Some(Source {
            site,
            db,
            explicit_anchor: self.production_start.is_some(),
            tzdb_dir: self.production_tzdb_dir,
            tzdb_version: self.production_tzdb_version,
            derived_from: self.production_derived_from,
            start: self.production_start.unwrap_or_else(|| {
                "2026-01-15T16:00:00Z"
                    .parse()
                    .expect("valid default production start")
            }),
        })
    }
}

#[derive(Clone)]
pub(crate) struct Source {
    pub(crate) site: Site,
    pub(crate) db: PathBuf,
    pub(crate) start: DateTime<Utc>,
    pub(crate) explicit_anchor: bool,
    pub(crate) tzdb_dir: Option<PathBuf>,
    pub(crate) tzdb_version: Option<String>,
    pub(crate) derived_from: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Calendar {
    site_id: String,
    active_version: u64,
    timezone: Tz,
    work_centers: Vec<Center>,
    shifts: Vec<Shift>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_item_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    item_number_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_receipt_inspection: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_route_work_center: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RunSettings {
    calendar: Calendar,
    start_seconds: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_rules: Option<site_time::FrozenRules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) derived_from: Option<String>,
}

impl Source {
    pub(crate) fn snapshot(&self) -> anyhow::Result<RunSettings> {
        let db = Connection::open_with_flags(
            &self.db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )?;
        db.busy_timeout(Duration::from_secs(2))?;
        let active = settings_versions::active(&db, self.site.id(), &self.site.initial())?;
        let calendar: Calendar = serde_json::from_value(active)?;
        anyhow::ensure!(calendar.site_id == self.site.id(), "invalid settings site");
        let time_rules = site_time::FrozenRules::load(
            calendar.timezone.name(),
            self.tzdb_dir.as_deref(),
            self.tzdb_version.as_deref(),
            self.explicit_anchor,
        )?;
        Ok(RunSettings {
            calendar,
            start_seconds: self.start.timestamp(),
            time_rules: Some(time_rules),
            derived_from: self.derived_from.clone(),
        })
    }
}

#[derive(Serialize)]
pub(crate) struct WorkCenterShift<'a> {
    work_center: &'a str,
    active: bool,
    pub(crate) shift_id: Option<&'a str>,
    local_time: String,
}

impl RunSettings {
    pub(crate) fn factory_settings(&self) -> impl Serialize + '_ {
        &self.calendar
    }

    pub(crate) fn start_seconds(&self) -> i64 {
        self.start_seconds
    }

    pub(crate) fn time_anchor(&self) -> Value {
        let local = self.local_time(0).ok();
        let rules_status = match (local.is_some(), self.time_rules.is_some()) {
            (true, true) => "frozen",
            (true, false) => "legacy_baseline",
            (false, _) => "unavailable",
        };
        json!({
            "start_utc": DateTime::<Utc>::from_timestamp(self.start_seconds, 0),
            "anchor_source": self.time_rules.as_ref().map_or("legacy_unknown", |rules| &rules.anchor_source),
            "site_timezone": self.calendar.timezone.name(),
            "timezone_rules_version": self.time_rules.as_ref().map_or(site_time::BASELINE, |rules| &rules.version),
            "rules_status": rules_status,
            "calendar_version": self.version(),
            "anchor_local": local.map(|time| time.to_rfc3339()),
        })
    }

    pub(crate) fn site(&self) -> &str {
        &self.calendar.site_id
    }

    pub(crate) fn timezone_name(&self) -> &str {
        self.calendar.timezone.name()
    }

    pub(crate) fn version(&self) -> u64 {
        self.calendar.active_version
    }

    pub(crate) fn has_work_center(&self, center: &str) -> bool {
        self.work_center(center).is_some()
    }

    pub(crate) fn default_item_unit(&self) -> Option<&str> {
        self.calendar.default_item_unit.as_deref()
    }

    pub(crate) fn item_number_prefix(&self) -> Option<&str> {
        self.calendar.item_number_prefix.as_deref()
    }

    pub(crate) fn default_receipt_inspection(&self) -> Option<bool> {
        self.calendar.default_receipt_inspection
    }

    pub(crate) fn default_route_work_center(&self) -> Option<&str> {
        self.calendar.default_route_work_center.as_deref()
    }

    pub(crate) fn dispatch_rejection(
        &self,
        action: Action,
        args: &Map<String, Value>,
        clock: u64,
    ) -> anyhow::Result<Option<Value>> {
        let Some(field) = dispatch_field(action) else {
            return Ok(None);
        };
        let Some(center) = args.get(field).and_then(Value::as_str) else {
            return Ok(None);
        };
        if !self
            .work_center(center)
            .is_some_and(|configured| configured.active)
        {
            return Ok(Some(
                json!({"ok":false,"code":"WORK_CENTER_UNAVAILABLE","field":field,
                "work_center":center,"settings_version":self.version()}),
            ));
        }
        let local = self.local_time(clock)?;
        if self.active_shift(center, &local)?.is_some() {
            return Ok(None);
        }
        Ok(Some(
            json!({"ok":false,"code":"WORK_CENTER_OFF_SHIFT","field":field,
            "work_center":center,"settings_version":self.version(),"local_time":local.to_rfc3339()}),
        ))
    }

    pub(crate) fn off_shift(&self, center: &str, clock: u64) -> anyhow::Result<bool> {
        Ok(self
            .work_center_shift(center, clock)?
            .is_none_or(|shift| shift.shift_id.is_none()))
    }

    pub(crate) fn work_center_shift(
        &self,
        center: &str,
        clock: u64,
    ) -> anyhow::Result<Option<WorkCenterShift<'_>>> {
        let Some(configured) = self.work_center(center) else {
            return Ok(None);
        };
        let local = self.local_time(clock)?;
        let shift = if configured.active {
            self.active_shift(center, &local)?
        } else {
            None
        };
        Ok(Some(WorkCenterShift {
            work_center: &configured.work_center,
            active: configured.active,
            shift_id: shift.map(|shift| shift.shift_id.as_str()),
            local_time: local.to_rfc3339(),
        }))
    }

    pub(crate) fn staffed_minute(&self, center: &str, clock: u64) -> anyhow::Result<Option<bool>> {
        let Some(configured) = self.work_center(center) else {
            return Ok(None);
        };
        Ok(Some(
            configured.active
                && self
                    .active_shift(center, &self.local_time(clock)?)?
                    .is_some(),
        ))
    }

    pub(crate) fn analysis_calendar(
        &self,
        equipment: &str,
        center: &str,
        date: chrono::NaiveDate,
        stops: Option<&[crate::world_analysis::Window]>,
    ) -> anyhow::Result<(Value, Option<Range<u64>>)> {
        #[derive(Serialize)]
        struct ShiftWindow<'a> {
            shift_id: &'a str,
            work_center_id: &'a str,
            start_minute: u64,
            end_minute: u64,
        }

        // Inspect the run's minute grid around UTC midnight. Filtering by actual local
        // date handles repeated or skipped civil minutes without inventing a DST offset.
        let midnight = date
            .and_hms_opt(0, 0, 0)
            .expect("valid midnight")
            .and_utc()
            .timestamp();
        let approximate = (midnight - self.start_seconds).div_euclid(60);
        let mut day_bounds = None::<(u64, u64)>;
        let mut windows = Vec::<ShiftWindow<'_>>::new();
        let active = self
            .work_center(center)
            .is_some_and(|configured| configured.active);
        for clock in (approximate - 1440).max(0)..(approximate + 2880).max(0) {
            let clock = clock as u64;
            let local = self.local_time(clock)?;
            if local.date_naive() != date {
                continue;
            }
            let bounds = day_bounds.get_or_insert((clock, clock + 1));
            bounds.1 = clock + 1;
            if !active {
                continue;
            }
            let Some(shift) = self.active_shift(center, &local)? else {
                continue;
            };
            if let Some(last) = windows.last_mut()
                && last.shift_id == shift.shift_id
                && last.end_minute == clock
            {
                last.end_minute += 1;
            } else {
                windows.push(ShiftWindow {
                    shift_id: &shift.shift_id,
                    work_center_id: center,
                    start_minute: clock,
                    end_minute: clock + 1,
                });
            }
        }
        let planned_stops = stops.map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let (start, end) = day_bounds?;
                    let start_minute = entry.start_minute.max(start);
                    let end_minute = entry.end_minute.min(end);
                    (start_minute < end_minute).then(|| {
                        json!({
                            "start_minute":start_minute,"end_minute":end_minute
                        })
                    })
                })
                .collect::<Vec<_>>()
        });
        let midnight_at_anchor = self.local_time(0)?.time() == chrono::NaiveTime::MIN;
        let full_day = day_bounds
            .map(|(start, end)| start..end)
            .filter(|day| active && (day.start > 0 || midnight_at_anchor));
        Ok((
            json!({"equipment_id":equipment,"timezone":self.calendar.timezone.name(),
            "shift_windows":windows,"planned_stop_windows":planned_stops}),
            full_day,
        ))
    }

    fn work_center(&self, center: &str) -> Option<&Center> {
        self.calendar
            .work_centers
            .iter()
            .find(|configured| configured.work_center == center)
    }

    pub(crate) fn quality_day(&self, clock: u64) -> anyhow::Result<String> {
        Ok(self.local_time(clock)?.date_naive().to_string())
    }

    #[allow(dead_code)] // readonly open-day helper for cross-domain window resolution
    pub(crate) fn site_date(&self, clock: u64) -> anyhow::Result<NaiveDate> {
        Ok(self.local_time(clock)?.date_naive())
    }

    /// Shift that was active on this center in the previous committed minute, if any.
    #[allow(dead_code)] // readonly helper for previous-shift window resolution
    pub(crate) fn previous_shift(&self, center: &str, clock: u64) -> anyhow::Result<Option<&str>> {
        if clock == 0 {
            return Ok(None);
        }
        Ok(self
            .active_shift(center, &self.local_time(clock - 1)?)?
            .map(|shift| shift.shift_id.as_str()))
    }

    /// Expand a shift into UTC intervals by walking civil minute boundaries in UTC and matching civil
    /// time the same way as [`Self::active_shift`]. Fold days keep both civil occurrences;
    /// gap days skip missing civil minutes. Night shifts belong to the open (start) date.
    pub(crate) fn shift_intervals(
        &self,
        id: &str,
        open_date: NaiveDate,
    ) -> anyhow::Result<Option<(&str, Vec<(DateTime<FixedOffset>, DateTime<FixedOffset>)>)>> {
        let Some(shift) = self
            .calendar
            .shifts
            .iter()
            .find(|shift| shift.shift_id == id)
        else {
            return Ok(None);
        };
        if !self
            .work_center(&shift.work_center)
            .is_some_and(|center| center.active)
        {
            return Ok(None);
        }
        let (start_minute, end_minute) =
            minute(&shift.start_local)
                .zip(minute(&shift.end_local))
                .ok_or_else(|| anyhow::anyhow!("invalid stored shift interval"))?;
        // Cover the open date and the following civil morning for overnight shifts, plus
        // DST fold/gap margins, without inventing missing civil offsets.
        let midnight = open_date
            .and_hms_opt(0, 0, 0)
            .expect("valid midnight")
            .and_utc()
            .timestamp();
        let scan_end = midnight + 3 * 86_400;
        let project = |seconds| {
            let instant = DateTime::<Utc>::from_timestamp(seconds, 0)
                .ok_or_else(|| anyhow::anyhow!("production calendar time out of range"))?;
            self.project_time(instant)
        };
        let mut intervals = Vec::new();
        let mut interval_start = None;
        for seconds in (midnight - 86_400..scan_end).step_by(60) {
            let local = project(seconds)?;
            let time = (local.hour() * 60 + local.minute()) as u16;
            let belongs = if start_minute <= end_minute {
                (start_minute..end_minute).contains(&time) && local.date_naive() == open_date
            } else if time >= start_minute {
                local.date_naive() == open_date
            } else if time < end_minute {
                local.date_naive().pred_opt() == Some(open_date)
            } else {
                false
            };
            if belongs {
                interval_start.get_or_insert(local);
            } else if let Some(start) = interval_start.take() {
                intervals.push((start, local));
            }
        }
        if let Some(start) = interval_start {
            intervals.push((start, project(scan_end)?));
        }
        Ok(Some((shift.work_center.as_str(), intervals)))
    }

    #[cfg(test)]
    pub(crate) fn shift_scheduled_minutes(
        &self,
        id: &str,
        open_date: NaiveDate,
    ) -> anyhow::Result<Option<u64>> {
        let Some((_, intervals)) = self.shift_intervals(id, open_date)? else {
            return Ok(None);
        };
        Ok(Some(
            intervals
                .iter()
                .map(|(start, end)| u64::try_from((*end - *start).num_minutes()).unwrap_or(0))
                .sum(),
        ))
    }

    /// Outer envelope of [`Self::shift_intervals`] for callers that still need a single span.
    #[allow(dead_code)] // compatibility envelope; snapshots prefer intervals + scheduled minutes
    pub(crate) fn capacity_shift(
        &self,
        id: &str,
        date: NaiveDate,
    ) -> anyhow::Result<Option<(&str, DateTime<FixedOffset>, DateTime<FixedOffset>)>> {
        let Some((center, intervals)) = self.shift_intervals(id, date)? else {
            return Ok(None);
        };
        let Some((start, _)) = intervals.first() else {
            return Ok(None);
        };
        let Some((_, end)) = intervals.last() else {
            return Ok(None);
        };
        Ok(Some((center, *start, *end)))
    }

    pub(crate) fn minute_window(
        &self,
        start: DateTime<FixedOffset>,
        end: DateTime<FixedOffset>,
    ) -> Option<Range<u64>> {
        let minute = |time: DateTime<FixedOffset>| {
            u64::try_from(time.timestamp().checked_sub(self.start_seconds)?)
                .ok()
                .map(|seconds| seconds.div_ceil(60))
        };
        Some(minute(start)?..minute(end)?)
    }

    pub(crate) fn capacity_deduction(
        &self,
        start: DateTime<FixedOffset>,
        end: DateTime<FixedOffset>,
        from: u64,
        to: u64,
    ) -> Option<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
        let seconds = |clock| i128::from(self.start_seconds) + i128::from(clock) * 60;
        let from = seconds(from).max(i128::from(start.timestamp()));
        let to = seconds(to).min(i128::from(end.timestamp()));
        if from >= to {
            return None;
        }
        let local = |second: i128| {
            DateTime::<Utc>::from_timestamp(i64::try_from(second).ok()?, 0)
                .and_then(|instant| self.project_time(instant).ok())
        };
        local(from).zip(local(to))
    }

    pub(crate) fn capacity_availability(
        &self,
        center: &str,
        start: DateTime<FixedOffset>,
        end: DateTime<FixedOffset>,
    ) -> anyhow::Result<Option<Vec<Value>>> {
        let Some(configured) = self.work_center(center) else {
            return Ok(None);
        };
        let duration = (end - start).num_minutes();
        let mut blocks = Vec::new();
        let mut current = None;
        for offset in 0..duration {
            let local = self.project_time((start + TimeDelta::minutes(offset)).to_utc())?;
            if configured.active && self.active_shift(center, &local)?.is_some() {
                current.get_or_insert(offset);
            } else if let Some(from) = current.take() {
                blocks.push(json!({"start":from,"end":offset}));
            }
        }
        if let Some(from) = current {
            blocks.push(json!({"start":from,"end":duration}));
        }
        Ok(Some(blocks))
    }

    pub(crate) fn local_time(&self, clock: u64) -> anyhow::Result<DateTime<FixedOffset>> {
        let instant = DateTime::<Utc>::from_timestamp(self.start_seconds, 0)
            .zip(i64::try_from(clock).ok().and_then(TimeDelta::try_minutes))
            .and_then(|(start, elapsed)| start.checked_add_signed(elapsed))
            .ok_or_else(|| anyhow::anyhow!("production calendar time out of range"))?;
        self.project_time(instant)
    }

    fn legacy_zone(&self) -> anyhow::Result<Tz> {
        anyhow::ensure!(
            chrono_tz::IANA_TZDB_VERSION == site_time::BASELINE,
            "legacy site time rules unavailable"
        );
        Ok(self.calendar.timezone)
    }

    fn project_time(&self, instant: DateTime<Utc>) -> anyhow::Result<DateTime<FixedOffset>> {
        match &self.time_rules {
            Some(rules) => site_time::at(rules.zone()?, instant),
            None => Ok(instant.with_timezone(&self.legacy_zone()?).fixed_offset()),
        }
    }

    fn active_shift(
        &self,
        center: &str,
        local: &DateTime<FixedOffset>,
    ) -> anyhow::Result<Option<&Shift>> {
        let time = (local.hour() * 60 + local.minute()) as u16;
        for shift in self
            .calendar
            .shifts
            .iter()
            .filter(|shift| shift.work_center == center)
        {
            let (start, end) = minute(&shift.start_local)
                .zip(minute(&shift.end_local))
                .ok_or_else(|| anyhow::anyhow!("invalid stored shift interval"))?;
            let on_shift = if start <= end {
                (start..end).contains(&time)
            } else {
                time >= start || time < end
            };
            if on_shift {
                return Ok(Some(shift));
            }
        }
        Ok(None)
    }
}

/// Audit immutable run data before adopting another site's approved rule set.
#[derive(clap::Args)]
pub(crate) struct AuditArgs {
    #[arg(long)]
    db: PathBuf,
    #[arg(long)]
    run: Option<String>,
    #[arg(long)]
    production_tzdb_dir: PathBuf,
    #[arg(long)]
    production_tzdb_version: String,
}

pub(crate) fn audit(args: AuditArgs) -> anyhow::Result<Value> {
    let db = Connection::open_with_flags(&args.db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let archive: Option<(String, i64)> = if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='offline_preheat_checkpoint')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        db.query_row(
            "SELECT json_extract(state,'$.run'), json_extract(state,'$.timeline.clock')
             FROM offline_preheat_checkpoint WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    } else {
        None
    };
    let mut query = db.prepare(
        "SELECT r.id, s.snapshot, COALESCE(json_extract(d.state, '$.timeline.clock'), 0)
         FROM scenario_runs r LEFT JOIN scenario_run_settings s ON s.run = r.id
         LEFT JOIN des_runs d ON d.run = r.id
         WHERE (?1 IS NULL OR r.id = ?1) ORDER BY r.id",
    )?;
    let mut runs = Vec::new();
    let rows = query.query_map([args.run], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (run, snapshot, committed) = row?;
        let committed = archive
            .as_ref()
            .filter(|(id, _)| id == &run)
            .map_or(committed, |(_, clock)| *clock);
        let committed = u64::try_from(committed)?;
        let Some(settings) = snapshot
            .as_deref()
            .and_then(|value| serde_json::from_str::<RunSettings>(value).ok())
        else {
            runs.push(json!({"run":run,"committed_minute":committed,
                "comparison_unknown":"No readable frozen site calendar"}));
            continue;
        };
        let candidate = site_time::FrozenRules::load(
            settings.timezone_name(),
            Some(&args.production_tzdb_dir),
            Some(&args.production_tzdb_version),
            true,
        );
        let changes = candidate.and_then(|candidate| {
            let zone = candidate.zone()?;
            let mut changes: Vec<(u64, u64, i32, i32)> = Vec::new();
            for minute in 0..=committed {
                let before = settings.local_time(minute)?;
                let after = site_time::at(zone, before.to_utc())?;
                let offsets = (
                    before.offset().local_minus_utc(),
                    after.offset().local_minus_utc(),
                );
                if offsets.0 == offsets.1 {
                    continue;
                }
                if let Some(last) = changes.last_mut()
                    && last.1 == minute
                    && (last.2, last.3) == offsets
                {
                    last.1 += 1;
                } else {
                    changes.push((minute, minute + 1, offsets.0, offsets.1));
                }
            }
            Ok(changes
                .into_iter()
                .map(|(from, until, before, after)| {
                    json!({"from_minute":from,"until_minute":until,
                    "old_offset_seconds":before,"candidate_offset_seconds":after})
                })
                .collect::<Vec<_>>())
        });
        let mut report = json!({"run":run,"anchor":settings.time_anchor(),
            "committed_minute":committed,"candidate_version":args.production_tzdb_version,
            "derived_from":settings.derived_from});
        match changes {
            Ok(changes) => report["changed_intervals"] = json!(changes),
            Err(error) => report["comparison_unknown"] = json!(error.to_string()),
        }
        runs.push(report);
    }
    Ok(json!({"runs":runs}))
}

#[cfg(test)]
mod time_tests {
    use super::*;

    fn settings(zone: &str, start: &str, rules: Option<site_time::FrozenRules>) -> RunSettings {
        let mut calendar = Site::SiteA.initial();
        calendar["timezone"] = json!(zone);
        RunSettings {
            calendar: serde_json::from_value(calendar).unwrap(),
            start_seconds: start.parse::<DateTime<Utc>>().unwrap().timestamp(),
            time_rules: rules,
            derived_from: None,
        }
    }

    #[test]
    fn vancouver_rules_remain_distinct_after_serialization() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/timezones/2026e");
        let zone = "America/Vancouver";
        let start = "2026-11-01T10:00:00Z";
        for (version, directory, projection) in [
            ("2025b", None, "2026-11-01T02:00:00-08:00"),
            (
                "2026e",
                Some(fixture.as_path()),
                "2026-11-01T03:00:00-07:00",
            ),
        ] {
            let frozen =
                site_time::FrozenRules::load(zone, directory, directory.map(|_| version), true)
                    .unwrap();
            let before_restart = settings(zone, start, Some(frozen));
            let after_restart: RunSettings =
                serde_json::from_slice(&serde_json::to_vec(&before_restart).unwrap()).unwrap();
            assert_eq!(
                after_restart.local_time(0).unwrap().to_rfc3339(),
                projection
            );
            assert_eq!(
                after_restart.time_anchor()["timezone_rules_version"],
                version
            );
        }
        assert!(site_time::FrozenRules::load(zone, Some(&fixture), Some("2025b"), true).is_err());
        let legacy = settings(zone, start, None);
        assert_eq!(legacy.time_anchor()["rules_status"], "legacy_baseline");
        assert_eq!(
            legacy.local_time(0).unwrap().to_rfc3339(),
            "2026-11-01T02:00:00-08:00"
        );
    }

    #[test]
    fn frozen_new_york_rules_cross_midnight_and_both_dst_transitions() {
        let zone = "America/New_York";
        for (start, first, second) in [
            (
                "2026-01-16T04:59:00Z",
                "2026-01-15T23:59:00-05:00",
                "2026-01-16T00:00:00-05:00",
            ),
            (
                "2026-03-08T06:59:00Z",
                "2026-03-08T01:59:00-05:00",
                "2026-03-08T03:00:00-04:00",
            ),
            (
                "2026-11-01T05:59:00Z",
                "2026-11-01T01:59:00-04:00",
                "2026-11-01T01:00:00-05:00",
            ),
        ] {
            let frozen = site_time::FrozenRules::load(zone, None, None, true).unwrap();
            let run = settings(zone, start, Some(frozen));
            assert_eq!(run.local_time(0).unwrap().to_rfc3339(), first);
            assert_eq!(run.local_time(1).unwrap().to_rfc3339(), second);
        }
    }

    fn with_shift(
        zone: &str,
        start: &str,
        shift_id: &str,
        start_local: &str,
        end_local: &str,
    ) -> RunSettings {
        let frozen = site_time::FrozenRules::load(zone, None, None, true).unwrap();
        let mut run = settings(zone, start, Some(frozen));
        run.calendar.shifts = vec![Shift {
            shift_id: shift_id.into(),
            work_center: "MACH-01".into(),
            start_local: start_local.into(),
            end_local: end_local.into(),
        }];
        run
    }

    #[test]
    fn capacity_and_active_shift_agree_on_new_york_fold_60_minutes() {
        let run = with_shift(
            "America/New_York",
            "2026-11-01T04:00:00Z",
            "FOLD",
            "01:15",
            "01:45",
        );
        let date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let (_, intervals) = run.shift_intervals("FOLD", date).unwrap().unwrap();
        assert_eq!(intervals.len(), 2);
        assert_eq!(run.shift_scheduled_minutes("FOLD", date).unwrap(), Some(60));
        let (_, start, end) = run.capacity_shift("FOLD", date).unwrap().unwrap();
        assert_eq!((end - start).num_minutes(), 90);
        let mut active = 0u64;
        let window = run.minute_window(start, end).unwrap();
        for clock in window {
            let local = run.local_time(clock).unwrap();
            if run
                .active_shift("MACH-01", &local)
                .unwrap()
                .is_some_and(|shift| shift.shift_id == "FOLD")
            {
                active += 1;
            }
        }
        assert_eq!(active, 60);
    }

    #[test]
    fn shift_boundaries_do_not_depend_on_run_anchor() {
        let run = with_shift(
            "America/New_York",
            "2026-11-01T06:30:17Z",
            "FOLD",
            "01:15",
            "01:45",
        );
        let date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let (_, intervals) = run.shift_intervals("FOLD", date).unwrap().unwrap();
        let actual: Vec<_> = intervals
            .iter()
            .map(|(from, to)| (from.to_rfc3339(), to.to_rfc3339()))
            .collect();
        assert_eq!(
            actual,
            [
                (
                    "2026-11-01T01:15:00-04:00".into(),
                    "2026-11-01T01:45:00-04:00".into()
                ),
                (
                    "2026-11-01T01:15:00-05:00".into(),
                    "2026-11-01T01:45:00-05:00".into()
                ),
            ]
        );
    }

    #[test]
    fn capacity_shift_gap_day_skips_missing_0215() {
        let run = with_shift(
            "America/New_York",
            "2026-03-08T04:00:00Z",
            "GAP",
            "02:15",
            "02:45",
        );
        let date = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        let (_, intervals) = run.shift_intervals("GAP", date).unwrap().unwrap();
        assert!(intervals.is_empty());
        assert_eq!(run.shift_scheduled_minutes("GAP", date).unwrap(), Some(0));
        assert!(run.capacity_shift("GAP", date).unwrap().is_none());
    }

    #[test]
    fn analysis_calendar_new_york_transition_day_bounds_1380_and_1500() {
        let zone = "America/New_York";
        for (start, date, minutes) in [
            (
                "2026-03-07T05:00:00Z",
                NaiveDate::from_ymd_opt(2026, 3, 8).unwrap(),
                1380u64,
            ),
            (
                "2026-10-31T04:00:00Z",
                NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(),
                1500u64,
            ),
        ] {
            let frozen = site_time::FrozenRules::load(zone, None, None, true).unwrap();
            let run = settings(zone, start, Some(frozen));
            let (_, day) = run
                .analysis_calendar("EQ-1", "MACH-01", date, None)
                .unwrap();
            let day = day.expect("local day is reachable from the run anchor");
            assert_eq!(day.end - day.start, minutes, "{date}");
        }
    }

    #[test]
    fn night_shift_after_midnight_still_open_day() {
        let run = with_shift(
            "America/New_York",
            "2026-01-15T05:00:00Z",
            "NIGHT",
            "22:00",
            "06:00",
        );
        let open = NaiveDate::from_ymd_opt(2026, 1, 15).unwrap();
        let next = NaiveDate::from_ymd_opt(2026, 1, 16).unwrap();
        let (_, intervals) = run.shift_intervals("NIGHT", open).unwrap().unwrap();
        assert_eq!(
            run.shift_scheduled_minutes("NIGHT", open).unwrap(),
            Some(8 * 60)
        );
        let after_midnight = intervals.iter().any(|(start, end)| {
            (start.date_naive() == next
                && start.time() < chrono::NaiveTime::from_hms_opt(6, 0, 0).unwrap())
                || (end.date_naive() == next
                    && end.time() <= chrono::NaiveTime::from_hms_opt(6, 0, 0).unwrap())
        });
        assert!(after_midnight, "{intervals:?}");
        let next_start = run
            .shift_intervals("NIGHT", next)
            .unwrap()
            .unwrap()
            .1
            .first()
            .map(|(start, _)| start.time())
            .expect("next open date still has a night shift");
        assert_eq!(
            next_start,
            chrono::NaiveTime::from_hms_opt(22, 0, 0).unwrap()
        );
        assert_eq!(run.site_date(0).unwrap(), open);
        let morning = run
            .minute_window(intervals[0].0, intervals[0].1)
            .unwrap()
            .next()
            .unwrap();
        assert_eq!(
            run.previous_shift("MACH-01", morning + 1).unwrap(),
            Some("NIGHT")
        );
        assert_eq!(run.previous_shift("MACH-01", 0).unwrap(), None);
    }
}
