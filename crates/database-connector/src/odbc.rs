//! PostgreSQL and SQL Server through ODBC.
//!
//! Values are always bound as text and converted in the statement to the type of the column they
//! are compared to. Indexes stay usable that way, and no language or date setting of the server
//! changes a meaning. Selected columns come back as text for the same reason.
use std::{
    cell::{Cell as Flag, RefCell},
    collections::BTreeMap,
    ops::RangeInclusive,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::ensure;
use odbc_api::{
    Connection, ConnectionOptions, Cursor, Error, IntoParameter, environment, handles::Record,
    parameter::VarWCharBox,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{
    ReadError, hex,
    mapping::{Encoding, Entity, Mapping, PLAIN_FORMAT},
    query::{Cell, Column, Filter, Select, Syntax, quote_table, render},
};

/// Connections kept for the next read.
const IDLE: usize = 2;
const LOGIN_SECONDS: u32 = 5;
/// How long SQL Server may wait for a lock that a writer holds.
const LOCK_WAIT_MS: u32 = 5000;
/// Longer texts are not identifiers, names or codes.
const MAX_TEXT: usize = 4000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    Postgresql,
    SqlServer,
}

/// What a column holds, as far as reading and comparing it is concerned.
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Integer(RangeInclusive<i64>),
    Decimal,
    Float,
    Boolean,
    Text,
    Uuid,
    /// A type the customer defined. Readable, but not compared to anything.
    Named,
    Timestamp,
    Instant,
    Unsupported,
}

#[derive(Clone, Debug)]
struct ColumnType {
    /// The type as the database declares it. Part of the confirmed structure.
    declared: String,
    kind: Kind,
}

pub struct Odbc {
    dialect: Dialect,
    /// Holds the credentials. Never printed.
    connection: String,
    timeout: Duration,
    idle: Mutex<Vec<Open>>,
}

struct Open {
    connection: Connection<'static>,
    /// All queries of one read see the same data.
    consistent: bool,
}

impl Odbc {
    /// Checks what the mapping needs from this driver. Connects only when something is read.
    pub fn new(
        dialect: Dialect,
        connection: String,
        timeout: Duration,
        mapping: &Mapping,
    ) -> anyhow::Result<Self> {
        for entity in mapping.entities.values() {
            for (table, _) in entity.used_columns() {
                ensure!(
                    table.len() == 2 || (table.len() == 3 && dialect == Dialect::SqlServer),
                    "entity {}: name each table with its schema",
                    entity.kind.name()
                );
            }
        }
        Ok(Self {
            dialect,
            connection,
            timeout,
            idle: Mutex::default(),
        })
    }

    /// Reuses a connection that still answers, or opens a new one.
    pub fn session(&self) -> Result<Session<'_>, ReadError> {
        let deadline = Instant::now() + self.timeout;
        while let Some(open) = self.idle().pop() {
            if let Ok(session) = self.begin(open, deadline) {
                return Ok(session);
            }
        }
        // SQL Server's driver reports a closed port as a time limit that passed.
        let open = self.connect().map_err(|_| ReadError::Unavailable)?;
        self.begin(open, deadline)
    }

    /// The error codes of a failed connection, without the driver's text, which names the server.
    pub fn connection_problem(&self) -> Option<String> {
        self.connect().err().map(|error| match record(&error) {
            Some(record) => format!("SQLSTATE {}, code {}", state(record), record.native_error),
            None => "the driver gave no code".into(),
        })
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<Open>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn connect(&self) -> Result<Open, Error> {
        let connection = environment()?.connect_with_connection_string(
            &self.connection,
            ConnectionOptions {
                login_timeout_sec: Some(LOGIN_SECONDS),
                ..Default::default()
            },
        )?;
        let consistent = match self.dialect {
            Dialect::Postgresql => true,
            Dialect::SqlServer => {
                // Only the customer can allow snapshots. Without them each query is on its own.
                let allowed = rows(
                    &connection,
                    "SELECT CAST(snapshot_isolation_state AS varchar(3)) FROM sys.databases \
                     WHERE database_id = DB_ID()",
                    &[],
                    1,
                    Some(LOGIN_SECONDS as usize),
                    None,
                )?;
                let consistent = allowed == [[Some("1".to_owned())]];
                let level = if consistent {
                    "SNAPSHOT"
                } else {
                    "READ COMMITTED"
                };
                connection.execute(
                    &format!(
                        "SET LOCK_TIMEOUT {LOCK_WAIT_MS}; SET TRANSACTION ISOLATION LEVEL {level}"
                    ),
                    (),
                    None,
                )?;
                consistent
            }
        };
        connection.set_autocommit(false)?;
        Ok(Open {
            connection,
            consistent,
        })
    }

    fn begin(&self, open: Open, deadline: Instant) -> Result<Session<'_>, ReadError> {
        let first = match self.dialect {
            Dialect::Postgresql => "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY",
            Dialect::SqlServer => "SELECT 1",
        };
        open.connection
            .execute(first, (), Some(LOGIN_SECONDS as usize))
            .map_err(|error| classify(&error))?;
        Ok(Session {
            database: self,
            open: Some(open),
            deadline,
            sound: Flag::new(true),
            types: RefCell::default(),
        })
    }
}

pub struct Session<'a> {
    database: &'a Odbc,
    open: Option<Open>,
    deadline: Instant,
    /// Whether the connection may serve another read.
    sound: Flag<bool>,
    types: RefCell<BTreeMap<Vec<String>, BTreeMap<String, ColumnType>>>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        let Some(open) = self.open.take() else { return };
        // Ends the transaction. Nothing was written, and a snapshot must not stay open.
        let ended = open.connection.rollback().is_ok();
        let mut idle = self.database.idle();
        if ended && self.sound.get() && idle.len() < IDLE {
            idle.push(open);
        }
    }
}

impl Session<'_> {
    pub fn consistent(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.consistent)
    }

    fn ask(
        &self,
        sql: &str,
        values: &[String],
        limit: usize,
    ) -> Result<Vec<Vec<Option<String>>>, ReadError> {
        let open = self.open.as_ref().ok_or(ReadError::Unavailable)?;
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::TimedOut);
        }
        let read = || {
            let seconds = match self.database.dialect {
                Dialect::Postgresql => {
                    let limit = format!("SET LOCAL statement_timeout = {}", left.as_millis() + 1);
                    open.connection.execute(&limit, (), None)?;
                    None
                }
                Dialect::SqlServer => Some(left.as_secs_f64().ceil() as usize),
            };
            rows(
                &open.connection,
                sql,
                values,
                limit,
                seconds,
                Some(self.deadline),
            )
        };
        let result = read().map_err(|error| classify(&error));
        match result {
            Ok(_) if Instant::now() >= self.deadline => {
                self.sound.set(false);
                Err(ReadError::TimedOut)
            }
            Ok(rows) => Ok(rows),
            Err(error) => {
                self.sound.set(false);
                Err(error)
            }
        }
    }

    pub fn run(&self, select: &Select) -> Result<Vec<Vec<Cell>>, ReadError> {
        let mut tables = Vec::new();
        for table in [&select.table]
            .into_iter()
            .chain(select.joins.iter().map(|join| &join.table))
        {
            tables.push(self.columns(table)?);
        }
        let syntax = Typed {
            dialect: self.database.dialect,
            tables,
        };
        for column in &select.columns {
            syntax.column(column).ok_or(ReadError::SchemaChanged)?;
        }
        for filter in &select.filters {
            if let Some((column, value)) = compared(filter) {
                let kind = &syntax.column(column).ok_or(ReadError::SchemaChanged)?.kind;
                // Such a value cannot be in the column, and the database would report an error.
                if !fits(kind, value) {
                    return Ok(Vec::new());
                }
            }
        }
        let (sql, values) = render(select, &syntax);
        let values: Vec<_> = values.iter().map(written).collect();
        self.ask(&sql, &values, select.limit)?
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .zip(&select.columns)
                    .map(|(text, column)| {
                        let kind = &syntax.column(column).ok_or(ReadError::SchemaChanged)?.kind;
                        returned(kind, text)
                    })
                    .collect()
            })
            .collect()
    }

    pub fn schema_digest(&self, entity: &Entity) -> Result<String, ReadError> {
        let mut hash = Sha256::new();
        let mut tables = Vec::new();
        for (table, columns) in entity.used_columns() {
            let declared = self.columns(table)?;
            for column in columns {
                let kind = declared.get(column).ok_or(ReadError::SchemaChanged)?;
                hash.update(format!(
                    "{}\n{column}\n{}\n",
                    table.join("."),
                    kind.declared
                ));
            }
            tables.push(declared);
        }
        let kind = |column: &Column| &tables[column.table][&column.name].kind;
        let mut fitting = matches!(
            kind(&entity.key),
            Kind::Integer(_) | Kind::Decimal | Kind::Text | Kind::Uuid
        );
        for field in entity.fields.values() {
            fitting &= holds(kind(&field.column), &field.encoding);
        }
        for filter in &entity.filters {
            fitting &= compared(filter).is_none_or(|(column, value)| fits(kind(column), value));
        }
        if fitting {
            Ok(hex(hash))
        } else {
            Err(ReadError::TypeMismatch)
        }
    }

    pub fn may_write(&self, entity: &Entity) -> Result<bool, ReadError> {
        for (table, _) in entity.used_columns() {
            let sql = match self.database.dialect {
                Dialect::Postgresql => {
                    "SELECT CASE WHEN has_any_column_privilege(CAST(? AS text), 'INSERT,UPDATE') \
                     OR has_table_privilege(CAST(? AS text), 'DELETE,TRUNCATE') \
                     THEN '1' ELSE '0' END"
                }
                Dialect::SqlServer => {
                    "SELECT CASE WHEN 1 IN (HAS_PERMS_BY_NAME(?, 'OBJECT', 'INSERT'), \
                     HAS_PERMS_BY_NAME(?, 'OBJECT', 'UPDATE'), \
                     HAS_PERMS_BY_NAME(?, 'OBJECT', 'DELETE')) THEN '1' ELSE '0' END"
                }
            };
            let name = quote_table(&self.plain(), table);
            let values = vec![name; sql.matches('?').count()];
            if self.ask(sql, &values, 1)? != [[Some("0".to_owned())]] {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The tables and columns an entity uses, with their types, and whether an index starts with
    /// a column (or has it second, after the site). Views have no index of their own.
    pub fn describe(&self, entity: &Entity) -> Result<BTreeMap<String, String>, ReadError> {
        let mut result = BTreeMap::new();
        for (table, columns) in entity.used_columns() {
            let indexed = self.indexed(table)?;
            for (name, column) in self.columns(table)? {
                if columns.contains(name.as_str()) {
                    let index = if indexed.contains(&name) {
                        ", indexed"
                    } else {
                        ""
                    };
                    result.insert(
                        format!("{}.{name}", table.join(".")),
                        format!("{}{index}", column.declared),
                    );
                }
            }
        }
        Ok(result)
    }

    fn indexed(&self, table: &[String]) -> Result<Vec<String>, ReadError> {
        let sql = match self.database.dialect {
            Dialect::Postgresql => "SELECT CAST(a.attname AS text) FROM pg_catalog.pg_index i \
                 JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid \
                 AND a.attnum IN (i.indkey[0], i.indkey[1]) \
                 WHERE i.indrelid = CAST(CAST(? AS text) AS regclass)"
                .to_owned(),
            Dialect::SqlServer => {
                let catalog = self.catalog(table);
                format!(
                    "SELECT c.name FROM {catalog}sys.index_columns i \
                     JOIN {catalog}sys.columns c \
                     ON c.object_id = i.object_id AND c.column_id = i.column_id \
                     WHERE i.key_ordinal IN (1, 2) AND i.object_id = OBJECT_ID(?)"
                )
            }
        };
        let rows = self.ask(&sql, &[quote_table(&self.plain(), table)], 10_000)?;
        Ok(rows.into_iter().flatten().flatten().collect())
    }

    fn plain(&self) -> Typed {
        Typed {
            dialect: self.database.dialect,
            tables: Vec::new(),
        }
    }

    /// `[database].` in front of a system view, when the mapping names another database.
    fn catalog(&self, table: &[String]) -> String {
        match table {
            [database, _, _] => format!("{}.", self.plain().quote(database)),
            _ => String::new(),
        }
    }

    fn columns(&self, table: &[String]) -> Result<BTreeMap<String, ColumnType>, ReadError> {
        if let Some(known) = self.types.borrow().get(table) {
            return Ok(known.clone());
        }
        let [.., schema, name] = table else {
            return Err(ReadError::SchemaChanged);
        };
        // The upper case matters on a SQL Server that tells cases apart.
        let sql = format!(
            "SELECT COLUMN_NAME, DATA_TYPE, CAST(NUMERIC_PRECISION AS varchar(10)), \
             CAST(NUMERIC_SCALE AS varchar(10)) FROM {}INFORMATION_SCHEMA.COLUMNS \
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            self.catalog(table)
        );
        let mut columns = BTreeMap::new();
        for row in self.ask(&sql, &[schema.clone(), name.clone()], 5000)? {
            let [Some(column), Some(declared), precision, scale] = row.as_slice() else {
                return Err(ReadError::InvalidData);
            };
            let kind = self.database.dialect.kind(declared);
            let declared = match (&kind, precision, scale) {
                (Kind::Decimal, Some(precision), Some(scale)) => {
                    format!("{declared}({precision},{scale})")
                }
                _ => declared.clone(),
            };
            columns.insert(column.clone(), ColumnType { declared, kind });
        }
        self.types
            .borrow_mut()
            .insert(table.to_vec(), columns.clone());
        Ok(columns)
    }
}

impl Dialect {
    fn kind(self, declared: &str) -> Kind {
        let integer = |low: i64, high: i64| Kind::Integer(low..=high);
        match (self, declared) {
            (_, "smallint") => integer(i16::MIN.into(), i16::MAX.into()),
            (_, "int" | "integer") => integer(i32::MIN.into(), i32::MAX.into()),
            (_, "bigint") => integer(i64::MIN, i64::MAX),
            (Self::SqlServer, "tinyint") => integer(0, u8::MAX.into()),
            (_, "numeric" | "decimal") => Kind::Decimal,
            (Self::SqlServer, "money" | "smallmoney") => Kind::Decimal,
            (_, "real" | "float" | "double precision") => Kind::Float,
            (_, "boolean" | "bit") if self == Self::SqlServer || declared == "boolean" => {
                Kind::Boolean
            }
            (Self::Postgresql, "text" | "character varying" | "character") => Kind::Text,
            (Self::SqlServer, "varchar" | "nvarchar" | "char" | "nchar") => Kind::Text,
            (_, "uuid" | "uniqueidentifier") => Kind::Uuid,
            (Self::Postgresql, "USER-DEFINED") => Kind::Named,
            (Self::Postgresql, "timestamp without time zone") => Kind::Timestamp,
            (Self::SqlServer, "datetime" | "datetime2" | "smalldatetime") => Kind::Timestamp,
            (Self::Postgresql, "timestamp with time zone") => Kind::Instant,
            (Self::SqlServer, "datetimeoffset") => Kind::Instant,
            _ => Kind::Unsupported,
        }
    }
}

/// Whether a column of this type can hold what the mapping says.
fn holds(kind: &Kind, encoding: &Encoding) -> bool {
    match encoding {
        Encoding::Text | Encoding::Codes(_) => matches!(
            kind,
            Kind::Integer(_)
                | Kind::Decimal
                | Kind::Boolean
                | Kind::Text
                | Kind::Uuid
                | Kind::Named
        ),
        Encoding::Decimal => matches!(
            kind,
            Kind::Integer(_) | Kind::Decimal | Kind::Float | Kind::Text
        ),
        // A column that knows its offset must not be read as a local time, and the reverse.
        Encoding::Local { format, .. } => match kind {
            Kind::Timestamp => format == PLAIN_FORMAT,
            kind => *kind == Kind::Text,
        },
        Encoding::Instant => *kind == Kind::Instant,
        // As text, seconds would be compared letter by letter.
        Encoding::EpochSeconds | Encoding::EpochMillis => {
            matches!(kind, Kind::Integer(_) | Kind::Decimal)
        }
    }
}

fn compared(filter: &Filter) -> Option<(&Column, &Cell)> {
    match filter {
        Filter::Equals(column, value)
        | Filter::NotEquals(column, value)
        | Filter::LessThan(column, value)
        | Filter::AtLeast(column, value)
        | Filter::After(column, value) => Some((column, value)),
        Filter::IsNull(_) | Filter::IsNotNull(_) => None,
    }
}

/// Whether the database can convert the value to the type of the column.
fn fits(kind: &Kind, value: &Cell) -> bool {
    let text = written(value);
    match kind {
        Kind::Integer(range) => text.parse().is_ok_and(|number| range.contains(&number)),
        Kind::Decimal => {
            let digits = text.strip_prefix('-').unwrap_or(&text);
            (1..=18).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        }
        Kind::Boolean => matches!(text.as_str(), "0" | "1"),
        Kind::Uuid => {
            text.len() == 36
                && text.bytes().enumerate().all(|(index, byte)| {
                    if matches!(index, 8 | 13 | 18 | 23) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                })
        }
        Kind::Text => !text.contains('\0') && text.encode_utf16().count() <= MAX_TEXT,
        // Only the reads themselves compare these, with times they have written.
        Kind::Timestamp | Kind::Instant => true,
        Kind::Float | Kind::Named | Kind::Unsupported => false,
    }
}

fn written(value: &Cell) -> String {
    match value {
        Cell::Null => String::new(),
        Cell::Integer(number) => number.to_string(),
        Cell::Real(number) => number.to_string(),
        Cell::Text(text) => text.clone(),
    }
}

fn returned(kind: &Kind, text: Option<String>) -> Result<Cell, ReadError> {
    let Some(text) = text else {
        return Ok(Cell::Null);
    };
    match kind {
        Kind::Integer(_) => text.parse().map(Cell::Integer).ok(),
        Kind::Float => text.trim().parse().map(Cell::Real).ok(),
        _ => (text.encode_utf16().count() <= MAX_TEXT).then_some(Cell::Text(text)),
    }
    .ok_or(ReadError::InvalidData)
}

/// Writes a query for the declared types of its columns.
struct Typed {
    dialect: Dialect,
    tables: Vec<BTreeMap<String, ColumnType>>,
}

impl Typed {
    fn column(&self, column: &Column) -> Option<&ColumnType> {
        self.tables.get(column.table)?.get(&column.name)
    }
}

impl Syntax for Typed {
    fn limit_first(&self) -> bool {
        self.dialect == Dialect::SqlServer
    }

    fn quote(&self, name: &str) -> String {
        match self.dialect {
            Dialect::Postgresql => format!("\"{}\"", name.replace('"', "\"\"")),
            Dialect::SqlServer => format!("[{}]", name.replace(']', "]]")),
        }
    }

    fn output(&self, column: &Column, name: String) -> String {
        let Some(column) = self.column(column) else {
            return name;
        };
        // One character more than allowed shows that a text is too long.
        let long = MAX_TEXT + 1;
        match (self.dialect, &column.kind) {
            (Dialect::Postgresql, Kind::Text) => format!("left(CAST({name} AS text), {long})"),
            (Dialect::Postgresql, Kind::Timestamp) => {
                format!("to_char({name}, 'YYYY-MM-DD HH24:MI:SS')")
            }
            (Dialect::Postgresql, Kind::Instant) => {
                format!("to_char({name} AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')")
            }
            (Dialect::Postgresql, _) => format!("CAST({name} AS text)"),
            (Dialect::SqlServer, Kind::Text) => {
                format!("LEFT(CAST({name} AS nvarchar(max)), {long})")
            }
            (Dialect::SqlServer, Kind::Timestamp) => format!("CONVERT(varchar(19), {name}, 120)"),
            (Dialect::SqlServer, Kind::Instant) => {
                format!("CONVERT(varchar(19), SWITCHOFFSET({name}, '+00:00'), 120)")
            }
            // Style 3 keeps every digit of a float.
            (Dialect::SqlServer, Kind::Float) => format!("CONVERT(varchar(50), {name}, 3)"),
            // Style 2 keeps all four places of money.
            (Dialect::SqlServer, _) if column.declared.contains("money") => {
                format!("CONVERT(varchar(50), {name}, 2)")
            }
            (Dialect::SqlServer, _) => format!("CAST({name} AS varchar(50))"),
        }
    }

    fn value(&self, column: &Column) -> String {
        let Some(column) = self.column(column) else {
            return "?".into();
        };
        let declared = column.declared.as_str();
        match (self.dialect, &column.kind) {
            (Dialect::Postgresql, Kind::Decimal) => "CAST(? AS numeric)".into(),
            (Dialect::SqlServer, Kind::Decimal) => "CAST(? AS decimal(38,9))".into(),
            // With its own length, a longer value would be cut and then match.
            (Dialect::Postgresql, Kind::Text) if declared == "character" => {
                "CAST(? AS bpchar)".into()
            }
            (Dialect::SqlServer, Kind::Text) if declared.starts_with('n') => {
                "CAST(? AS nvarchar(4000))".into()
            }
            (Dialect::SqlServer, Kind::Text) => "CAST(? AS varchar(8000))".into(),
            // Style 120 does not depend on the language of the login.
            (Dialect::SqlServer, Kind::Timestamp) => format!("CONVERT({declared}, ?, 120)"),
            _ => format!("CAST(? AS {declared})"),
        }
    }
}

/// Runs a statement and reads up to `limit` rows as text.
fn rows(
    connection: &Connection<'_>,
    sql: &str,
    values: &[String],
    limit: usize,
    seconds: Option<usize>,
    deadline: Option<Instant>,
) -> Result<Vec<Vec<Option<String>>>, Error> {
    // Wide text, because the narrow kind depends on the locale of this process.
    let values: Vec<VarWCharBox> = values
        .iter()
        .map(|value| value.as_str().into_parameter())
        .collect();
    let mut result = Vec::new();
    let Some(mut cursor) = connection.execute(sql, values.as_slice(), seconds)? else {
        return Ok(result);
    };
    let width = odbc_api::ResultSetMetadata::num_result_cols(&mut cursor)? as u16;
    let mut buffer = Vec::with_capacity(256);
    while result.len() < limit {
        let Some(mut row) = cursor.next_row()? else {
            break;
        };
        let mut cells = Vec::with_capacity(width.into());
        for index in 1..=width {
            cells.push(
                row.get_wide_text(index, &mut buffer)?
                    .then(|| String::from_utf16_lossy(&buffer)),
            );
        }
        result.push(cells);
        // The caller reports the time limit.
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
    }
    Ok(result)
}

fn record(error: &Error) -> Option<&Record> {
    match error {
        Error::Diagnostics { record, .. } => Some(record),
        _ => None,
    }
}

fn state(record: &Record) -> &str {
    record.state.as_str()
}

fn classify(error: &Error) -> ReadError {
    let Some(record) = record(error) else {
        return ReadError::Unavailable;
    };
    // SQL Server reports a lock it waited for too long with a general state.
    if record.native_error == 1222 {
        return ReadError::TimedOut;
    }
    match state(record) {
        // Cancelled by the time limit of the driver or of PostgreSQL.
        "HYT00" | "HYT01" | "57014" => ReadError::TimedOut,
        // A table or column is gone.
        "42S02" | "42S22" | "42P01" | "42703" | "3F000" => ReadError::SchemaChanged,
        "42883" | "42804" => ReadError::TypeMismatch,
        state if state.starts_with("22") => ReadError::InvalidData,
        _ => ReadError::Unavailable,
    }
}
