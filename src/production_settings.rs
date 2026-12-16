use std::{ops::Range, path::PathBuf, time::Duration};

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OpenFlags};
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
}

impl ProductionArgs {
    pub(crate) fn source(self) -> Option<Source> {
        let (site, db) = self.production_site.zip(self.production_settings_db)?;
        Some(Source {
            site,
            db,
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
        Ok(RunSettings {
            calendar,
            start_seconds: self.start.timestamp(),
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

    pub(crate) fn site(&self) -> &str {
        &self.calendar.site_id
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

    pub(crate) fn capacity_shift(
        &self,
        id: &str,
        date: NaiveDate,
    ) -> anyhow::Result<Option<(&str, DateTime<Tz>, DateTime<Tz>)>> {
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
        let (from, to) = minute(&shift.start_local)
            .zip(minute(&shift.end_local))
            .ok_or_else(|| anyhow::anyhow!("invalid stored shift interval"))?;
        let end_date = if from < to {
            Some(date)
        } else {
            date.succ_opt()
        };
        let local = |date: NaiveDate, minute: u16| {
            date.and_hms_opt(u32::from(minute / 60), u32::from(minute % 60), 0)
        };
        let timezone = self.calendar.timezone;
        let start =
            local(date, from).and_then(|value| timezone.from_local_datetime(&value).earliest());
        let end = end_date
            .and_then(|date| local(date, to))
            .and_then(|value| timezone.from_local_datetime(&value).latest());
        Ok(start
            .zip(end)
            .filter(|(start, end)| start < end)
            .map(|(start, end)| (shift.work_center.as_str(), start, end)))
    }

    pub(crate) fn minute_window(
        &self,
        start: DateTime<Tz>,
        end: DateTime<Tz>,
    ) -> Option<Range<u64>> {
        let minute = |time: DateTime<Tz>| {
            u64::try_from(time.timestamp().checked_sub(self.start_seconds)?)
                .ok()
                .map(|seconds| seconds.div_ceil(60))
        };
        Some(minute(start)?..minute(end)?)
    }

    pub(crate) fn capacity_deduction(
        &self,
        start: DateTime<Tz>,
        end: DateTime<Tz>,
        from: u64,
        to: u64,
    ) -> Option<(DateTime<Tz>, DateTime<Tz>)> {
        let seconds = |clock| i128::from(self.start_seconds) + i128::from(clock) * 60;
        let from = seconds(from).max(i128::from(start.timestamp()));
        let to = seconds(to).min(i128::from(end.timestamp()));
        if from >= to {
            return None;
        }
        let local = |second: i128| {
            DateTime::<Utc>::from_timestamp(i64::try_from(second).ok()?, 0)
                .map(|instant| instant.with_timezone(&self.calendar.timezone))
        };
        local(from).zip(local(to))
    }

    pub(crate) fn capacity_availability(
        &self,
        center: &str,
        start: DateTime<Tz>,
        end: DateTime<Tz>,
    ) -> anyhow::Result<Option<Vec<Value>>> {
        let Some(configured) = self.work_center(center) else {
            return Ok(None);
        };
        let duration = (end - start).num_minutes();
        let mut blocks = Vec::new();
        let mut current = None;
        for offset in 0..duration {
            let local = start + TimeDelta::minutes(offset);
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

    pub(crate) fn local_time(&self, clock: u64) -> anyhow::Result<DateTime<Tz>> {
        Ok(DateTime::<Utc>::from_timestamp(self.start_seconds, 0)
            .zip(i64::try_from(clock).ok().and_then(TimeDelta::try_minutes))
            .and_then(|(start, elapsed)| start.checked_add_signed(elapsed))
            .ok_or_else(|| anyhow::anyhow!("production calendar time out of range"))?
            .with_timezone(&self.calendar.timezone))
    }

    fn active_shift(&self, center: &str, local: &DateTime<Tz>) -> anyhow::Result<Option<&Shift>> {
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
