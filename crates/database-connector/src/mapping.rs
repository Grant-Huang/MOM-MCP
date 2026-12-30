//! The customer-specific configuration, checked completely before anything is read.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, ensure};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::Value;

use crate::query::{Cell, Column, Filter, Join};

const MAX_BYTES: u64 = 256 * 1024;

/// Statuses a customer's work order codes may stand for.
pub const ORDER_STATUSES: [&str; 10] = [
    "planned",
    "released",
    "ready",
    "dispatched",
    "running",
    "paused",
    "blocked",
    "held",
    "complete",
    "cancelled",
];

/// Equipment states, the same eight the simulated source publishes.
pub const EQUIPMENT_STATES: [&str; 8] = [
    "running",
    "idle",
    "starved",
    "blocked",
    "fault",
    "repair",
    "changeover",
    "planned_stop",
];

const DISPOSITIONS: [&str; 2] = ["good", "scrap"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    mapping_version: String,
    /// Shown to people as the origin. Say so here when the data is simulated.
    source_label: String,
    site: SiteDocument,
    access: Access,
    /// Applied to every entity that does not name its own.
    scope: Option<Condition>,
    entities: BTreeMap<EntityKind, EntityDocument>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SiteDocument {
    id: String,
    timezone: Tz,
}

/// The conditions under which one shared read-only account is allowed. All must hold.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    single_site: bool,
    select_only_account: bool,
    same_visibility_for_all_users: bool,
    /// Where the confirmation is filed. Never published.
    record: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    column: String,
    #[serde(alias = "equals")]
    value: Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    ProcessRoute,
    WorkOrder,
    Equipment,
    EquipmentState,
    Output,
    /// One row that states up to when the database is complete.
    Cutoff,
}

impl EntityKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::ProcessRoute => "process_route",
            Self::WorkOrder => "work_order",
            Self::Equipment => "equipment",
            Self::EquipmentState => "equipment_state",
            Self::Output => "output",
            Self::Cutoff => "cutoff",
        }
    }

    /// Field, what it holds, and whether the entity is useless without it.
    fn fields(self) -> &'static [(&'static str, Holds, bool)] {
        use Holds::{Code, Quantity, Text, Time};
        match self {
            Self::ProcessRoute => &[
                ("route_id", Text, true),
                ("revision", Text, true),
                ("document", Text, true),
            ],
            Self::WorkOrder => &[
                ("number", Text, true),
                ("status", Code(&ORDER_STATUSES), true),
                ("product_name", Text, false),
                ("planned_quantity", Quantity, false),
                ("due_at", Time, false),
            ],
            Self::Equipment => &[
                ("equipment_id", Text, true),
                ("equipment_name", Text, false),
                ("equipment_type", Text, false),
                ("line_id", Text, false),
                ("work_center_id", Text, false),
            ],
            Self::EquipmentState => &[
                ("equipment_id", Text, true),
                ("state", Code(&EQUIPMENT_STATES), true),
                ("start_at", Time, true),
                ("end_at", Time, true),
            ],
            Self::Output => &[
                ("at", Time, true),
                ("good_quantity", Quantity, false),
                ("scrap_quantity", Quantity, false),
                ("quantity", Quantity, false),
                ("disposition", Code(&DISPOSITIONS), false),
                ("equipment_id", Text, false),
                ("reverses", Text, false),
            ],
            Self::Cutoff => &[("as_of", Time, true)],
        }
    }
}

#[derive(Clone, Copy)]
enum Holds {
    Text,
    Quantity,
    Time,
    Code(&'static [&'static str]),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntityDocument {
    from: String,
    #[serde(default)]
    joins: Vec<JoinDocument>,
    key: String,
    scope: Option<Condition>,
    /// Keep only rows with these values.
    #[serde(default)]
    only: Vec<Condition>,
    /// Drop rows with these values, such as a deletion mark.
    #[serde(default)]
    exclude: Vec<Condition>,
    fields: BTreeMap<String, FieldDocument>,
    /// Digest of the structure people confirmed. `database-check` prints it.
    confirmed_schema: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinDocument {
    #[serde(rename = "as")]
    alias: String,
    table: String,
    on: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldDocument {
    column: String,
    #[serde(rename = "type")]
    kind: Option<TypeName>,
    unit: Option<String>,
    zone: Option<Tz>,
    format: Option<String>,
    codes: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum TypeName {
    Text,
    Decimal,
    LocalDatetime,
    Instant,
    EpochSeconds,
    EpochMillis,
}

/// Local date-time spellings whose text order is their time order, so ranges can be compared.
pub const PLAIN_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const FORMATS: [&str; 4] = [
    PLAIN_FORMAT,
    "%Y-%m-%dT%H:%M:%S",
    "%Y/%m/%d %H:%M:%S",
    "%Y%m%d%H%M%S",
];

#[derive(Clone, Debug)]
pub enum Encoding {
    Text,
    Decimal,
    Local {
        zone: Tz,
        format: String,
    },
    /// A column type that carries its own offset.
    Instant,
    EpochSeconds,
    EpochMillis,
    Codes(BTreeMap<String, String>),
}

#[derive(Clone, Debug)]
pub struct Field {
    pub column: Column,
    pub encoding: Encoding,
    pub unit: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Entity {
    pub kind: EntityKind,
    pub table: Vec<String>,
    pub joins: Vec<Join>,
    pub key: Column,
    /// Scope and constant conditions. Every query on the entity carries them.
    pub filters: Vec<Filter>,
    pub fields: BTreeMap<String, Field>,
    pub confirmed_schema: Option<String>,
}

pub struct Mapping {
    pub version: String,
    pub source_label: String,
    pub site: String,
    pub timezone: Tz,
    pub entities: BTreeMap<EntityKind, Entity>,
}

impl Mapping {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        ensure!(
            std::fs::metadata(path)?.len() <= MAX_BYTES,
            "the mapping is too large"
        );
        Self::parse(&std::fs::read(path)?)
    }

    pub fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        let document: Document = serde_json::from_slice(bytes)?;
        for (name, text) in [
            ("mapping_version", &document.mapping_version),
            ("source_label", &document.source_label),
            ("site.id", &document.site.id),
        ] {
            ensure!(
                !text.trim().is_empty() && text.chars().count() <= 120,
                "{name} is empty or too long"
            );
        }
        let access = &document.access;
        ensure!(
            access.single_site
                && access.select_only_account
                && access.same_visibility_for_all_users
                && !access.record.trim().is_empty(),
            "one shared account needs a single site, SELECT rights only, users who may all see \
             the same data, and a record of that confirmation"
        );
        ensure!(!document.entities.is_empty(), "no entity is mapped");
        let entities = document
            .entities
            .into_iter()
            .map(|(kind, entity)| {
                let entity = Entity::compile(kind, entity, document.scope.as_ref())
                    .with_context(|| format!("entity {}", kind.name()))?;
                Ok((kind, entity))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        ensure!(
            !entities.contains_key(&EntityKind::EquipmentState)
                || entities.contains_key(&EntityKind::Equipment),
            "equipment_state needs equipment"
        );
        Ok(Self {
            version: document.mapping_version,
            source_label: document.source_label,
            site: document.site.id,
            timezone: document.site.timezone,
            entities,
        })
    }
}

impl Entity {
    fn compile(
        kind: EntityKind,
        document: EntityDocument,
        shared_scope: Option<&Condition>,
    ) -> anyhow::Result<Self> {
        let table = table(&document.from)?;
        let mut aliases: Vec<String> = Vec::new();
        let mut joins = Vec::new();
        ensure!(document.joins.len() <= 4, "too many joins");
        for join in &document.joins {
            identifier(&join.alias)?;
            ensure!(!aliases.contains(&join.alias), "a join name is repeated");
            ensure!(!join.on.is_empty(), "a join needs at least one column pair");
            let on = join
                .on
                .iter()
                .map(|(near, far)| {
                    identifier(far)?;
                    Ok((column(near, &aliases)?, far.clone()))
                })
                .collect::<anyhow::Result<_>>()?;
            joins.push(Join {
                table: self::table(&join.table)?,
                on,
            });
            aliases.push(join.alias.clone());
        }
        let scope = document
            .scope
            .as_ref()
            .or(shared_scope)
            .context("the site condition is missing")?;
        let mut filters = vec![Filter::Equals(
            column(&scope.column, &aliases)?,
            constant(&scope.value)?,
        )];
        for condition in &document.only {
            filters.push(Filter::Equals(
                column(&condition.column, &aliases)?,
                constant(&condition.value)?,
            ));
        }
        for condition in &document.exclude {
            filters.push(Filter::NotEquals(
                column(&condition.column, &aliases)?,
                constant(&condition.value)?,
            ));
        }
        let known = kind.fields();
        for name in document.fields.keys() {
            ensure!(
                known.iter().any(|(known, ..)| known == name),
                "unknown field {name}"
            );
        }
        let mut fields = BTreeMap::new();
        for &(name, holds, required) in known {
            let Some(field) = document.fields.get(name) else {
                ensure!(!required, "field {name} is missing");
                continue;
            };
            let field =
                Field::compile(field, holds, &aliases).with_context(|| format!("field {name}"))?;
            fields.insert(name.to_owned(), field);
        }
        if kind == EntityKind::Output {
            check_output(&fields)?;
        }
        Ok(Self {
            kind,
            table,
            joins,
            key: column(&document.key, &aliases)?,
            filters,
            fields,
            confirmed_schema: document.confirmed_schema,
        })
    }

    /// Every table with the columns the mapping uses, for the structure digest.
    pub fn used_columns(&self) -> Vec<(&[String], BTreeSet<&str>)> {
        let mut used = vec![(self.table.as_slice(), BTreeSet::new())];
        for join in &self.joins {
            used.push((join.table.as_slice(), BTreeSet::new()));
        }
        for (index, join) in self.joins.iter().enumerate() {
            for (near, far) in &join.on {
                used[near.table].1.insert(near.name.as_str());
                used[index + 1].1.insert(far.as_str());
            }
        }
        let conditions = self.filters.iter().filter_map(|filter| match filter {
            Filter::Equals(column, _) | Filter::NotEquals(column, _) => Some(column),
            _ => None,
        });
        for column in conditions
            .chain([&self.key])
            .chain(self.fields.values().map(|field| &field.column))
        {
            used[column.table].1.insert(column.name.as_str());
        }
        used
    }
}

/// Either separate good and scrap columns, or one quantity with a code that tells them apart.
fn check_output(fields: &BTreeMap<String, Field>) -> anyhow::Result<()> {
    let has = |name: &str| fields.contains_key(name);
    let separate = has("good_quantity") && !has("quantity") && !has("disposition");
    let coded =
        has("quantity") && has("disposition") && !has("good_quantity") && !has("scrap_quantity");
    ensure!(
        separate || coded,
        "map good_quantity (and scrap_quantity), or quantity with disposition"
    );
    let units: BTreeSet<_> = fields
        .values()
        .filter_map(|field| field.unit.as_deref())
        .collect();
    ensure!(units.len() == 1, "good and scrap quantities differ in unit");
    Ok(())
}

impl Field {
    fn compile(document: &FieldDocument, holds: Holds, aliases: &[String]) -> anyhow::Result<Self> {
        let kind = document.kind;
        let is_time = matches!(holds, Holds::Time);
        ensure!(
            document.codes.is_some() == matches!(holds, Holds::Code(_)),
            "codes belong to coded fields, and those need them"
        );
        ensure!(
            document.unit.is_some() == matches!(holds, Holds::Quantity),
            "a unit belongs to quantities, and those need one"
        );
        ensure!(
            (document.zone.is_some() || document.format.is_some()) <= is_time,
            "zone and format belong to local times"
        );
        let encoding = match holds {
            Holds::Text => {
                ensure!(matches!(kind, None | Some(TypeName::Text)), "must be text");
                Encoding::Text
            }
            Holds::Quantity => {
                ensure!(kind == Some(TypeName::Decimal), "must be decimal");
                Encoding::Decimal
            }
            Holds::Code(targets) => {
                ensure!(matches!(kind, None | Some(TypeName::Text)), "must be text");
                let codes = document.codes.clone().unwrap_or_default();
                ensure!(!codes.is_empty(), "no code is registered");
                for target in codes.values() {
                    ensure!(
                        targets.contains(&target.as_str()),
                        "{target} is not one of {}",
                        targets.join(", ")
                    );
                }
                Encoding::Codes(codes)
            }
            Holds::Time => match kind {
                Some(TypeName::LocalDatetime) => {
                    let format = document.format.as_deref().unwrap_or(FORMATS[0]);
                    ensure!(FORMATS.contains(&format), "unsupported date-time format");
                    Encoding::Local {
                        zone: document.zone.context("a local time needs its zone")?,
                        format: format.to_owned(),
                    }
                }
                Some(
                    absolute @ (TypeName::Instant | TypeName::EpochSeconds | TypeName::EpochMillis),
                ) => {
                    ensure!(
                        document.zone.is_none() && document.format.is_none(),
                        "an instant or epoch time has no zone or format"
                    );
                    match absolute {
                        TypeName::Instant => Encoding::Instant,
                        TypeName::EpochSeconds => Encoding::EpochSeconds,
                        _ => Encoding::EpochMillis,
                    }
                }
                _ => anyhow::bail!("must be a time"),
            },
        };
        if let Some(unit) = &document.unit {
            ensure!(
                !unit.trim().is_empty() && unit.chars().count() <= 32,
                "the unit is empty or too long"
            );
        }
        Ok(Self {
            column: column(&document.column, aliases)?,
            encoding,
            unit: document.unit.clone(),
        })
    }
}

/// Names are quoted by the driver. What could end a quoted name is refused here already.
fn identifier(name: &str) -> anyhow::Result<()> {
    ensure!(
        !name.is_empty()
            && name.chars().count() <= 128
            && name.trim() == name
            && !name
                .chars()
                .any(|c| c.is_control() || matches!(c, '"' | '\'' | '`' | '[' | ']' | ';' | '.')),
        "invalid table or column name"
    );
    Ok(())
}

fn table(name: &str) -> anyhow::Result<Vec<String>> {
    let parts: Vec<String> = name.split('.').map(str::to_owned).collect();
    ensure!(parts.len() <= 3, "invalid table name");
    parts.iter().try_for_each(|part| identifier(part))?;
    Ok(parts)
}

/// `NAME` is a column of the base table, `alias.NAME` one of a joined table.
fn column(name: &str, aliases: &[String]) -> anyhow::Result<Column> {
    let (table, name) = match name.split_once('.') {
        None => (0, name),
        Some((alias, name)) => (
            1 + aliases
                .iter()
                .position(|known| known == alias)
                .context("a column names an unknown join")?,
            name,
        ),
    };
    identifier(name)?;
    Ok(Column {
        table,
        name: name.to_owned(),
    })
}

fn constant(value: &Value) -> anyhow::Result<Cell> {
    match value {
        Value::String(text) => Ok(Cell::Text(text.clone())),
        Value::Number(number) => Ok(Cell::Integer(
            number
                .as_i64()
                .context("a condition needs a whole number")?,
        )),
        _ => anyhow::bail!("a condition needs a text or a whole number"),
    }
}
