//! Rows to standard records. What cannot be converted is counted by reason, never guessed.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
    time::Duration,
};

use chrono::{DateTime, LocalResult, NaiveDateTime, TimeDelta, TimeZone, Utc};
use serde_json::{Value, json};

use crate::{
    ReadError,
    database::{Database, Session},
    mapping::{Encoding, Entity, EntityKind, Field, Mapping, PLAIN_FORMAT},
    query::{Cell, Column, Filter, Select},
};

pub type Instant = DateTime<Utc>;

/// A read that needs more must name a shorter window.
const MAX_ROWS: usize = 50_000;
pub const MAX_EQUIPMENT: usize = 1000;
/// Ranges are widened by this much in the database and applied exactly here, because local times
/// repeat or skip an hour and text comparisons know nothing about it.
const SLACK: TimeDelta = TimeDelta::hours(26);

/// An exact quantity with nine decimal places.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Decimal(i128);

impl Decimal {
    const PLACES: usize = 9;
    const ONE: i128 = 10_i128.pow(Self::PLACES as u32);

    pub fn parse(text: &str) -> Option<Self> {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let fraction = fraction.trim_end_matches('0');
        let plain = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if whole.is_empty()
            || whole.len() > 15
            || fraction.len() > Self::PLACES
            || !plain(whole)
            || !plain(fraction)
        {
            return None;
        }
        let scaled: i128 = format!("{whole}{fraction:0<width$}", width = Self::PLACES)
            .parse()
            .ok()?;
        Some(Self(if negative { -scaled } else { scaled }))
    }

    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    /// Whole numbers stay integers. Others are the double nearest to the exact sum.
    pub fn json(self) -> Value {
        if self.0 % Self::ONE == 0 {
            json!((self.0 / Self::ONE) as i64)
        } else {
            json!(self.to_string().parse::<f64>().expect("decimal text"))
        }
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let (whole, fraction) = (self.0.abs() / Self::ONE, self.0.abs() % Self::ONE);
        write!(f, "{sign}{whole}")?;
        if fraction != 0 {
            let text = format!("{fraction:0width$}", width = Self::PLACES);
            write!(f, ".{}", text.trim_end_matches('0'))?;
        }
        Ok(())
    }
}

impl std::ops::Add for Decimal {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
}

impl std::ops::Sub for Decimal {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0)
    }
}

/// How many rows could not be used, by reason.
pub type Gaps = BTreeMap<&'static str, u64>;

pub(crate) fn count(gaps: &mut Gaps, reason: &'static str) {
    *gaps.entry(reason).or_default() += 1;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Moment {
    At(Instant),
    Missing,
    /// The clock was set back, so the local time happened twice.
    Repeated([Instant; 2]),
    /// The clock was set forward over this local time.
    Skipped,
    Invalid,
}

impl Moment {
    pub fn known(self) -> Option<Instant> {
        match self {
            Self::At(at) => Some(at),
            _ => None,
        }
    }

    /// Why there is no instant.
    pub fn issue(self) -> Option<&'static str> {
        match self {
            Self::At(_) => None,
            Self::Missing => Some("TIME_MISSING"),
            Self::Repeated(_) => Some("LOCAL_TIME_AMBIGUOUS"),
            Self::Skipped => Some("LOCAL_TIME_NONEXISTENT"),
            Self::Invalid => Some("TIME_INVALID"),
        }
    }
}

/// A coded value: the standard meaning, or the source's own text when no meaning is registered.
#[derive(Clone, Debug, PartialEq)]
pub struct Coded {
    pub value: Option<String>,
    pub source: Option<String>,
}

impl Coded {
    pub fn issue(&self) -> Option<&'static str> {
        match (&self.value, &self.source) {
            (Some(_), _) => None,
            (None, Some(_)) => Some("unmapped"),
            (None, None) => Some("missing"),
        }
    }
}

pub struct WorkOrder {
    pub number: String,
    pub status: Coded,
    pub product_name: Option<String>,
    pub planned_quantity: Option<Decimal>,
    pub due_at: Moment,
}

pub struct Equipment {
    pub id: String,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub line: Option<String>,
    pub center: Option<String>,
}

pub struct StateRow {
    pub equipment: Option<String>,
    pub state: Coded,
    pub start: Moment,
    /// `Missing` means the state still holds.
    pub end: Moment,
}

pub struct OutputRow {
    pub key: String,
    pub at: Moment,
    pub good: Option<Decimal>,
    pub scrap: Option<Decimal>,
    pub equipment: Option<String>,
    /// Key of the record this one takes back, fully or by its quantity.
    pub reverses: Option<String>,
    /// Quantity of a reversal whose disposition does not matter.
    pub quantity: Option<Decimal>,
    pub issue: Option<&'static str>,
}

struct Row<'a> {
    key: Cell,
    cells: BTreeMap<&'a str, Cell>,
}

/// The mapping with its database. Cheap to share between requests.
pub struct Source {
    pub mapping: Mapping,
    pub database: Database,
}

impl Source {
    pub fn new(mapping: Mapping, database: Database) -> Self {
        Self { mapping, database }
    }

    pub fn has(&self, kind: EntityKind) -> bool {
        self.mapping.entities.contains_key(&kind)
    }

    pub fn has_field(&self, kind: EntityKind, field: &str) -> bool {
        self.mapping
            .entities
            .get(&kind)
            .is_some_and(|entity| entity.fields.contains_key(field))
    }

    pub fn unit(&self, kind: EntityKind) -> Option<&str> {
        self.mapping
            .entities
            .get(&kind)?
            .fields
            .values()
            .find_map(|field| field.unit.as_deref())
    }

    /// The structure digest now, for people to confirm and for the start to compare.
    pub fn schema_digest(&self, kind: EntityKind) -> Result<String, ReadError> {
        self.database
            .session()?
            .schema_digest(&self.mapping.entities[&kind])
    }

    pub fn read(&self) -> Result<Read<'_>, ReadError> {
        Ok(Read {
            source: self,
            session: self.database.session()?,
        })
    }
}

/// One consistent look at the database.
pub struct Read<'a> {
    source: &'a Source,
    session: Session<'a>,
}

impl<'a> Read<'a> {
    /// Refuses to read a structure that nobody confirmed, also when it changed after the start.
    fn entity(&self, kind: EntityKind) -> Result<&'a Entity, ReadError> {
        let entity = &self.source.mapping.entities[&kind];
        let digest = self.session.schema_digest(entity)?;
        if entity.confirmed_schema.as_ref() == Some(&digest) {
            Ok(entity)
        } else {
            Err(ReadError::SchemaChanged)
        }
    }

    /// Reads rows that meet the conditions. `more` tells that `cap` left some out.
    fn select(
        &self,
        entity: &'a Entity,
        filters: &[Filter],
        cap: usize,
        order: Option<Column>,
    ) -> Result<(Vec<Row<'a>>, bool), ReadError> {
        let names: Vec<&str> = entity.fields.keys().map(String::as_str).collect();
        let mut columns = vec![entity.key.clone()];
        columns.extend(entity.fields.values().map(|field| field.column.clone()));
        let mut rows = self.session.run(&Select {
            table: entity.table.clone(),
            joins: entity.joins.clone(),
            columns,
            filters: [&entity.filters, filters].concat(),
            order,
            limit: cap + 1,
        })?;
        let mut keys = BTreeSet::new();
        for row in &rows {
            // A join that finds two partners repeats the key and would count things twice.
            if !keys.insert(text(&row[0]).ok_or(ReadError::InvalidData)?) {
                return Err(ReadError::InvalidData);
            }
        }
        let more = rows.len() > cap;
        rows.truncate(cap);
        let rows = rows.into_iter().map(|cells| {
            let mut cells = cells.into_iter();
            Row {
                key: cells.next().expect("the key is selected first"),
                cells: names.iter().copied().zip(cells).collect(),
            }
        });
        Ok((rows.collect(), more))
    }

    /// The first `cap` rows in key order, and whether there are more.
    fn first(
        &self,
        entity: &'a Entity,
        filters: &[Filter],
        cap: usize,
    ) -> Result<(Vec<Row<'a>>, bool), ReadError> {
        self.select(entity, filters, cap, Some(entity.key.clone()))
    }

    /// Every row that meets one of the conditions, in an order that does not change.
    ///
    /// Each condition is its own query, so that each can use an index. Without a snapshot a row may
    /// move from one to the next in between; what was read last is then the newer one.
    fn all(
        &self,
        entity: &'a Entity,
        conditions: &[&[Filter]],
        cap: usize,
    ) -> Result<Vec<Row<'a>>, ReadError> {
        let mut found = BTreeMap::new();
        for filters in conditions {
            let (rows, more) = self.select(entity, filters, cap, None)?;
            found.extend(rows.into_iter().map(|row| (text(&row.key), row)));
            if more || found.len() > cap {
                return Err(ReadError::TooManyRows);
            }
        }
        Ok(found.into_values().collect())
    }

    /// Up to when the database is complete, if the customer's database says so.
    pub fn cutoff(&self) -> Result<Option<Instant>, ReadError> {
        if !self.source.has(EntityKind::Cutoff) {
            return Ok(None);
        }
        let entity = self.entity(EntityKind::Cutoff)?;
        let (rows, more) = self.first(entity, &[], 1)?;
        match (rows.first(), more) {
            (Some(row), false) => row
                .moment(entity, "as_of")
                .known()
                .map(Some)
                .ok_or(ReadError::InvalidData),
            _ => Err(ReadError::InvalidData),
        }
    }

    /// Read one scoped MES revision. Recheck exact keys even under a loose SQL collation.
    pub fn process_route(
        &self,
        route_id: &str,
        revision: &str,
    ) -> Result<Option<String>, ReadError> {
        let entity = self.entity(EntityKind::ProcessRoute)?;
        let keys = [("route_id", route_id), ("revision", revision)];
        let filters = keys.map(|(name, value)| {
            Filter::Equals(
                entity.fields[name].column.clone(),
                Cell::Text(value.to_owned()),
            )
        });
        let (mut rows, more) = self.first(entity, &filters, 1)?;
        let Some(mut row) = rows.pop() else {
            return Ok(None);
        };
        if more
            || keys.iter().any(
                |(name, value)| !matches!(row.cell(name), Cell::Text(actual) if actual == value),
            )
        {
            return Err(ReadError::InvalidData);
        }
        match row.cells.remove("document") {
            Some(Cell::Text(document)) => Ok(Some(document)),
            _ => Err(ReadError::InvalidData),
        }
    }

    pub fn work_orders(
        &self,
        number: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<WorkOrder>, bool), ReadError> {
        let entity = self.entity(EntityKind::WorkOrder)?;
        let filter = number.map(|number| {
            Filter::Equals(
                entity.fields["number"].column.clone(),
                Cell::Text(number.to_owned()),
            )
        });
        let (rows, more) = self.first(entity, filter.as_slice(), limit)?;
        let mut orders = Vec::new();
        for row in &rows {
            orders.push(WorkOrder {
                number: row.text("number").ok_or(ReadError::InvalidData)?,
                status: row.coded(entity, "status"),
                product_name: row.text("product_name"),
                planned_quantity: row.decimal("planned_quantity")?,
                due_at: row.moment(entity, "due_at"),
            });
        }
        if let Some(number) = number {
            // The database may ignore case or accents. An identifier does not.
            orders.retain(|order: &WorkOrder| order.number == number.trim());
            if orders.len() > 1 || more {
                return Err(ReadError::InvalidData);
            }
        }
        Ok((orders, more))
    }

    pub fn equipment(&self) -> Result<Vec<Equipment>, ReadError> {
        let entity = self.entity(EntityKind::Equipment)?;
        let mut list: Vec<_> = self
            .all(entity, &[&[]], MAX_EQUIPMENT)?
            .iter()
            .map(|row| {
                Ok(Equipment {
                    id: row.text("equipment_id").ok_or(ReadError::InvalidData)?,
                    name: row.text("equipment_name"),
                    kind: row.text("equipment_type"),
                    line: row.text("line_id"),
                    center: row.text("work_center_id"),
                })
            })
            .collect::<Result<_, ReadError>>()?;
        list.sort_by(|a, b| a.id.cmp(&b.id));
        if list.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err(ReadError::InvalidData);
        }
        Ok(list)
    }

    /// States that may touch the window. The caller applies the exact bounds.
    pub fn states(&self, window: &Range<Instant>) -> Result<Vec<StateRow>, ReadError> {
        let entity = self.entity(EntityKind::EquipmentState)?;
        let (start, end) = (&entity.fields["start_at"], &entity.fields["end_at"]);
        let started = Filter::LessThan(start.column.clone(), start.bound(window.end + SLACK));
        let ended = Filter::After(end.column.clone(), end.bound(window.start - SLACK));
        let rows = self.all(
            entity,
            &[
                &[Filter::IsNull(start.column.clone())],
                &[started.clone(), Filter::IsNull(end.column.clone())],
                &[started, ended],
            ],
            MAX_ROWS,
        )?;
        Ok(rows
            .iter()
            .map(|row| StateRow {
                equipment: row.text("equipment_id"),
                state: row.coded(entity, "state"),
                start: row.moment(entity, "start_at"),
                end: row.moment(entity, "end_at"),
            })
            .collect())
    }

    /// Output that may lie in the window, with every later record that takes some of it back.
    pub fn output(&self, window: &Range<Instant>) -> Result<Vec<OutputRow>, ReadError> {
        let entity = self.entity(EntityKind::Output)?;
        let at = &entity.fields["at"];
        let (from, to) = (at.bound(window.start - SLACK), at.bound(window.end + SLACK));
        let undated = [Filter::IsNull(at.column.clone())];
        let inside = [
            Filter::AtLeast(at.column.clone(), from),
            Filter::LessThan(at.column.clone(), to.clone()),
        ];
        let mut conditions: Vec<&[Filter]> = vec![&undated, &inside];
        let later;
        if let Some(reverses) = entity.fields.get("reverses") {
            later = [
                Filter::AtLeast(at.column.clone(), to),
                Filter::IsNotNull(reverses.column.clone()),
            ];
            conditions.push(&later);
        }
        let rows = self.all(entity, &conditions, MAX_ROWS)?;
        rows.iter().map(|row| row.output(entity)).collect()
    }
}

impl Row<'_> {
    fn cell(&self, field: &str) -> &Cell {
        self.cells.get(field).unwrap_or(&Cell::Null)
    }

    fn text(&self, field: &str) -> Option<String> {
        text(self.cell(field))
    }

    fn decimal(&self, field: &str) -> Result<Option<Decimal>, ReadError> {
        let value = match self.cell(field) {
            // A binary column only approximates decimals, so its noise is rounded away.
            Cell::Real(number) => Some(format!("{number:.9}")),
            other => text(other),
        };
        match value {
            None => Ok(None),
            Some(text) => Decimal::parse(&text)
                .map(Some)
                .ok_or(ReadError::InvalidData),
        }
    }

    fn coded(&self, entity: &Entity, field: &str) -> Coded {
        let source = self.text(field);
        let value = match entity.fields.get(field).map(|field| &field.encoding) {
            Some(Encoding::Codes(codes)) => source.as_ref().and_then(|code| codes.get(code)),
            _ => None,
        };
        Coded {
            value: value.cloned(),
            source,
        }
    }

    fn moment(&self, entity: &Entity, field: &str) -> Moment {
        entity
            .fields
            .get(field)
            .map_or(Moment::Missing, |declared| {
                declared.moment(self.cell(field))
            })
    }

    fn output(&self, entity: &Entity) -> Result<OutputRow, ReadError> {
        let mut row = OutputRow {
            key: text(&self.key).ok_or(ReadError::InvalidData)?,
            at: self.moment(entity, "at"),
            good: self.decimal("good_quantity")?,
            scrap: self.decimal("scrap_quantity")?,
            equipment: self.text("equipment_id"),
            reverses: self.text("reverses"),
            quantity: self.decimal("quantity")?,
            issue: None,
        };
        if entity.fields.contains_key("quantity") {
            let disposition = self.coded(entity, "disposition");
            match (disposition.value.as_deref(), row.quantity) {
                (_, None) => row.issue = Some("QUANTITY_MISSING"),
                (Some("good"), quantity) => row.good = quantity,
                (Some("scrap"), quantity) => row.scrap = quantity,
                _ => row.issue = Some("DISPOSITION_UNMAPPED"),
            }
        } else if row.good.is_none()
            || (entity.fields.contains_key("scrap_quantity") && row.scrap.is_none())
        {
            row.issue = Some("QUANTITY_MISSING");
        }
        Ok(row)
    }
}

/// Fixed-width columns pad with spaces, and an empty text says as little as no value.
fn text(cell: &Cell) -> Option<String> {
    let text = match cell {
        Cell::Null => return None,
        Cell::Integer(number) => number.to_string(),
        Cell::Real(number) => number.to_string(),
        Cell::Text(text) => text.trim().to_owned(),
    };
    (!text.is_empty()).then_some(text)
}

impl Field {
    /// An instant the way the column stores it, for a range condition.
    fn bound(&self, at: Instant) -> Cell {
        match &self.encoding {
            Encoding::Local { zone, format } => Cell::Text(
                at.with_timezone(zone)
                    .naive_local()
                    .format(format)
                    .to_string(),
            ),
            Encoding::Instant => Cell::Text(at.format("%Y-%m-%d %H:%M:%S +00:00").to_string()),
            Encoding::EpochMillis => Cell::Integer(at.timestamp_millis()),
            _ => Cell::Integer(at.timestamp()),
        }
    }

    fn moment(&self, cell: &Cell) -> Moment {
        let Some(text) = text(cell) else {
            return Moment::Missing;
        };
        let instant = |at: Option<Instant>| at.map_or(Moment::Invalid, Moment::At);
        match &self.encoding {
            Encoding::EpochSeconds => instant(
                text.parse()
                    .ok()
                    .and_then(|n| DateTime::from_timestamp(n, 0)),
            ),
            Encoding::EpochMillis => {
                instant(text.parse().ok().and_then(DateTime::from_timestamp_millis))
            }
            // Drivers return these in UTC.
            Encoding::Instant => instant(
                NaiveDateTime::parse_from_str(&text, PLAIN_FORMAT)
                    .ok()
                    .map(|at| at.and_utc()),
            ),
            Encoding::Local { zone, format } => {
                // Fractions of a second only follow; they do not change the order.
                let whole = text
                    .split_once('.')
                    .map_or(text.as_str(), |(whole, _)| whole);
                let Ok(local) = NaiveDateTime::parse_from_str(whole, format) else {
                    return Moment::Invalid;
                };
                match zone.from_local_datetime(&local) {
                    LocalResult::Single(at) => Moment::At(at.to_utc()),
                    LocalResult::Ambiguous(a, b) => Moment::Repeated([a.to_utc(), b.to_utc()]),
                    LocalResult::None => Moment::Skipped,
                }
            }
            _ => Moment::Invalid,
        }
    }
}

/// How long one read may take in the database, all its queries together.
pub const TIME_LIMIT: Duration = Duration::from_secs(10);
