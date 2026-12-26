//! The SQLite driver. Used for simulated customer databases; it proves nothing about the others.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rusqlite::{Connection, ErrorCode, OpenFlags, params_from_iter, types::ValueRef};
use sha2::{Digest, Sha256};

use crate::{
    ReadError, hex,
    mapping::{Encoding, Entity},
    query::{Cell, Column, Select, Syntax, render},
};

/// How often SQLite asks whether the time limit has passed, in virtual machine steps.
const STEPS: i32 = 1000;

#[derive(Clone)]
pub struct Sqlite {
    path: PathBuf,
    timeout: Duration,
}

impl Sqlite {
    pub fn new(path: PathBuf, timeout: Duration) -> Self {
        Self { path, timeout }
    }

    /// Opens a connection for one read. All its queries see the same data and share one time limit.
    /// A new connection each time also notices a file that was removed or replaced.
    pub fn session(&self) -> Result<Session, ReadError> {
        Session::open(&self.path, self.timeout)
    }
}

pub struct Session {
    connection: Connection,
    deadline: Instant,
}

impl Session {
    fn open(path: &Path, timeout: Duration) -> Result<Self, ReadError> {
        let deadline = Instant::now() + timeout;
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| ReadError::Unavailable)?;
        let ready = || -> rusqlite::Result<()> {
            connection.busy_timeout(timeout)?;
            connection.progress_handler(STEPS, Some(move || Instant::now() >= deadline))?;
            connection.execute_batch("PRAGMA query_only=ON; BEGIN")
        };
        ready().map_err(|_| ReadError::Unavailable)?;
        Ok(Self {
            connection,
            deadline,
        })
    }

    pub fn run(&self, select: &Select) -> Result<Vec<Vec<Cell>>, ReadError> {
        let (sql, values) = render(select, &Plain);
        let read = || -> rusqlite::Result<Vec<Vec<Cell>>> {
            let mut statement = self.connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(values.iter().map(bind)))?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(
                    (0..select.columns.len())
                        .map(|index| cell(row.get_ref(index)?))
                        .collect::<rusqlite::Result<_>>()?,
                );
            }
            Ok(result)
        };
        read().map_err(|error| self.classify(&error))
    }

    fn classify(&self, error: &rusqlite::Error) -> ReadError {
        match error.sqlite_error_code() {
            Some(ErrorCode::OperationInterrupted) => ReadError::TimedOut,
            _ if Instant::now() >= self.deadline => ReadError::TimedOut,
            // The generic code of a failed prepare: a table or column is gone.
            Some(ErrorCode::Unknown) => ReadError::SchemaChanged,
            None => ReadError::InvalidData,
            Some(_) => ReadError::Unavailable,
        }
    }

    /// Digest of the names and declared types of what an entity uses. Other columns may change.
    pub fn schema_digest(&self, entity: &Entity) -> Result<String, ReadError> {
        // SQLite has no type that carries an offset.
        if entity
            .fields
            .values()
            .any(|field| matches!(field.encoding, Encoding::Instant))
        {
            return Err(ReadError::TypeMismatch);
        }
        let mut hash = Sha256::new();
        for (table, columns) in entity.used_columns() {
            let declared = self.columns(table)?;
            for column in columns {
                // SQLite names ignore case, as in the query itself.
                let kind = declared
                    .get(&column.to_ascii_lowercase())
                    .ok_or(ReadError::SchemaChanged)?;
                hash.update(format!("{}\n{column}\n{kind}\n", table.join(".")));
            }
        }
        Ok(hex(hash))
    }

    fn columns(&self, table: &[String]) -> Result<BTreeMap<String, String>, ReadError> {
        let (schema, name) = match table {
            [name] => ("main", name),
            [schema, name] => (schema.as_str(), name),
            _ => return Err(ReadError::SchemaChanged),
        };
        let read = || -> rusqlite::Result<_> {
            self.connection
                .prepare("SELECT lower(name), upper(type) FROM pragma_table_info(?1, ?2)")?
                .query_map([name.as_str(), schema], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect()
        };
        read().map_err(|error| self.classify(&error))
    }
}

struct Plain;

/// SQLite compares by the column's own affinity, so values need no type here.
impl Syntax for Plain {
    fn limit_first(&self) -> bool {
        false
    }

    fn quote(&self, name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    fn output(&self, _: &Column, name: String) -> String {
        name
    }

    fn value(&self, _: &Column) -> String {
        "?".into()
    }
}

fn bind(cell: &Cell) -> rusqlite::types::Value {
    use rusqlite::types::Value;
    match cell {
        Cell::Null => Value::Null,
        Cell::Integer(number) => Value::Integer(*number),
        Cell::Real(number) => Value::Real(*number),
        Cell::Text(text) => Value::Text(text.clone()),
    }
}

fn cell(value: ValueRef<'_>) -> rusqlite::Result<Cell> {
    Ok(match value {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(number) => Cell::Integer(number),
        ValueRef::Real(number) => Cell::Real(number),
        ValueRef::Text(text) => Cell::Text(
            std::str::from_utf8(text)
                .map_err(rusqlite::Error::Utf8Error)?
                .to_owned(),
        ),
        ValueRef::Blob(_) => return Err(rusqlite::Error::InvalidQuery),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_query_is_stopped_at_the_time_limit() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let writer = Connection::open(file.path()).unwrap();
        writer
            .execute_batch(
                "CREATE VIEW slow AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n)
                 SELECT i, 'P' AS site FROM n WHERE i < 0",
            )
            .unwrap();
        let session = Sqlite::new(file.path().into(), Duration::from_millis(100))
            .session()
            .unwrap();
        let name = |name: &str| Column {
            table: 0,
            name: name.into(),
        };
        let began = Instant::now();
        let result = session.run(&Select {
            table: vec!["slow".into()],
            joins: Vec::new(),
            columns: vec![name("i")],
            filters: Vec::new(),
            order: Some(name("i")),
            limit: 1,
        });
        assert_eq!(result.unwrap_err(), ReadError::TimedOut);
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_connection_cannot_write() {
        let file = tempfile::NamedTempFile::new().unwrap();
        Connection::open(file.path())
            .unwrap()
            .execute_batch("CREATE TABLE t(a)")
            .unwrap();
        let session = Sqlite::new(file.path().into(), Duration::from_secs(1))
            .session()
            .unwrap();
        assert!(session.connection.execute("DELETE FROM t", []).is_err());
    }
}
