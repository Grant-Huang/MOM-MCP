//! Read-only access to a customer's database through a reviewed, declarative mapping.
//!
//! * `mapping` is the only customer-specific part. It names tables and columns, never SQL.
//! * `query` is what the rest of the crate asks a database for, independent of its dialect.
//! * `sqlite` and `odbc` run those queries. `database` picks one of them.
//! * `records` turns rows into standard records, and says why a value could not be used.
//! * `facts` computes metrics from standard records, the same way for every customer.
pub mod database;
pub mod facts;
pub mod mapping;
#[cfg(feature = "odbc")]
pub mod odbc;
pub mod query;
pub mod records;
pub mod sqlite;

use std::fmt;

/// Why a read failed. The texts name no table, column, path or database message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadError {
    /// The database cannot be opened or read.
    Unavailable,
    /// The time limit passed. The query was stopped in the database.
    TimedOut,
    /// Tables or columns differ from the ones people confirmed.
    SchemaChanged,
    /// A column holds another type than the mapping says.
    TypeMismatch,
    /// Rows contradict the mapping, such as a repeated key.
    InvalidData,
    /// More rows than one read may load.
    TooManyRows,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "the database is not available",
            Self::TimedOut => "the database did not answer in time",
            Self::SchemaChanged => "the database structure differs from the confirmed one",
            Self::TypeMismatch => "a column holds another type than its mapping says",
            Self::InvalidData => "the database returned rows that contradict the mapping",
            Self::TooManyRows => "the read covers too many rows",
        })
    }
}

impl std::error::Error for ReadError {}

fn hex(hash: sha2::Sha256) -> String {
    use sha2::Digest;
    let bytes = hash.finalize();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
