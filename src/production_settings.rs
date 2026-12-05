use std::{path::PathBuf, time::Duration};

use chrono::{DateTime, TimeDelta, Timelike, Utc};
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
    shift_id: Option<&'a str>,
    local_time: String,
}

impl RunSettings {
    pub(crate) fn factory_settings(&self) -> impl Serialize + '_ {
        &self.calendar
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

    fn work_center(&self, center: &str) -> Option<&Center> {
        self.calendar
            .work_centers
            .iter()
            .find(|configured| configured.work_center == center)
    }

    fn local_time(&self, clock: u64) -> anyhow::Result<DateTime<Tz>> {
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
