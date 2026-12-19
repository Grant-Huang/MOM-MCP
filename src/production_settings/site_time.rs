use std::{path::Path, sync::OnceLock};

use chrono::{DateTime, Datelike, FixedOffset, NaiveDateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use tz::{TimeZone, datetime::FoundDateTimeKind};

pub(super) const BASELINE: &str = "2025b";

#[derive(Deserialize, Serialize)]
pub(super) struct FrozenRules {
    pub(super) version: String,
    pub(super) anchor_source: String,
    tzif: Vec<u8>,
    #[serde(skip)]
    zone: OnceLock<TimeZone>,
}

impl FrozenRules {
    pub(super) fn load(
        name: &str,
        directory: Option<&Path>,
        expected: Option<&str>,
        explicit_anchor: bool,
    ) -> anyhow::Result<Self> {
        let (version, tzif) = if let Some(directory) = directory {
            let metadata = std::fs::read_to_string(directory.join("tzdata.zi"))?;
            let version = metadata
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("# version "))
                .and_then(|line| line.split_whitespace().next());
            anyhow::ensure!(
                version == expected && version.is_some(),
                "approved time zone rules version does not match tzdata.zi"
            );
            (
                version.unwrap().to_owned(),
                std::fs::read(directory.join(name))?,
            )
        } else {
            anyhow::ensure!(
                jiff_tzdb::VERSION == Some(BASELINE),
                "built-in time zone rules version mismatch"
            );
            let (_, bytes) =
                jiff_tzdb::get(name).ok_or_else(|| anyhow::anyhow!("unknown site time zone"))?;
            (BASELINE.to_owned(), bytes.to_vec())
        };
        let rules = Self {
            version,
            anchor_source: if explicit_anchor {
                "configured"
            } else {
                "example_default"
            }
            .to_owned(),
            tzif,
            zone: OnceLock::new(),
        };
        rules.zone()?;
        Ok(rules)
    }

    pub(super) fn zone(&self) -> anyhow::Result<&TimeZone> {
        if let Some(zone) = self.zone.get() {
            return Ok(zone);
        }
        let zone = TimeZone::from_tz_data(&self.tzif)?;
        Ok(self.zone.get_or_init(|| zone))
    }
}

pub(super) fn at(zone: &TimeZone, instant: DateTime<Utc>) -> anyhow::Result<DateTime<FixedOffset>> {
    let seconds = zone.find_local_time_type(instant.timestamp())?.ut_offset();
    let offset =
        FixedOffset::east_opt(seconds).ok_or_else(|| anyhow::anyhow!("invalid site UTC offset"))?;
    Ok(instant.with_timezone(&offset))
}

#[allow(dead_code)] // retained for earliest/latest civil resolution outside minute walks
pub(super) fn resolve(
    zone: &TimeZone,
    local: NaiveDateTime,
    latest: bool,
) -> Option<DateTime<FixedOffset>> {
    let choices = tz::DateTime::find(
        local.year(),
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
        local.nanosecond(),
        zone.as_ref(),
    )
    .ok()?
    .into_inner();
    let mut choices = choices.into_iter().filter_map(|choice| match choice {
        FoundDateTimeKind::Normal(date) => Some(date),
        FoundDateTimeKind::Skipped { .. } => None,
    });
    let date = if latest {
        choices.next_back()
    } else {
        choices.next()
    }?;
    at(
        zone,
        DateTime::from_timestamp(date.unix_time(), local.nanosecond())?,
    )
    .ok()
}
