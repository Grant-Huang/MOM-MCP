//! The database behind a source, whichever driver it needs.
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use crate::{
    ReadError,
    mapping::Entity,
    query::{Cell, Select},
    sqlite::{self, Sqlite},
};

pub enum Database {
    Sqlite(Sqlite),
    #[cfg(feature = "odbc")]
    Odbc(crate::odbc::Odbc),
}

/// One read. All its queries share one time limit.
pub enum Session<'a> {
    Sqlite(sqlite::Session),
    #[cfg(feature = "odbc")]
    Odbc(crate::odbc::Session<'a>),
    #[cfg(not(feature = "odbc"))]
    #[doc(hidden)]
    Never(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

impl Database {
    pub fn sqlite(path: PathBuf, timeout: Duration) -> Self {
        Self::Sqlite(Sqlite::new(path, timeout))
    }

    /// Error codes of a connection that cannot be made, for the person who sets it up.
    pub fn connection_problem(&self) -> Option<String> {
        match self {
            Self::Sqlite(_) => None,
            #[cfg(feature = "odbc")]
            Self::Odbc(database) => database.connection_problem(),
        }
    }

    pub fn session(&self) -> Result<Session<'_>, ReadError> {
        match self {
            Self::Sqlite(database) => Ok(Session::Sqlite(database.session()?)),
            #[cfg(feature = "odbc")]
            Self::Odbc(database) => Ok(Session::Odbc(database.session()?)),
        }
    }
}

impl Session<'_> {
    pub fn run(&self, select: &Select) -> Result<Vec<Vec<Cell>>, ReadError> {
        match self {
            Self::Sqlite(session) => session.run(select),
            #[cfg(feature = "odbc")]
            Self::Odbc(session) => session.run(select),
            #[cfg(not(feature = "odbc"))]
            Self::Never(never, _) => match *never {},
        }
    }

    /// Digest of the names and types of what an entity uses. Other columns may change.
    pub fn schema_digest(&self, entity: &Entity) -> Result<String, ReadError> {
        match self {
            Self::Sqlite(session) => session.schema_digest(entity),
            #[cfg(feature = "odbc")]
            Self::Odbc(session) => session.schema_digest(entity),
            #[cfg(not(feature = "odbc"))]
            Self::Never(never, _) => match *never {},
        }
    }

    /// Whether all queries of this read see the same data.
    pub fn consistent(&self) -> bool {
        match self {
            Self::Sqlite(_) => true,
            #[cfg(feature = "odbc")]
            Self::Odbc(session) => session.consistent(),
            #[cfg(not(feature = "odbc"))]
            Self::Never(never, _) => match *never {},
        }
    }

    /// Type of every column an entity uses, and whether an index can find rows by it.
    pub fn describe(&self, entity: &Entity) -> Result<BTreeMap<String, String>, ReadError> {
        let _ = entity;
        match self {
            Self::Sqlite(_) => Ok(BTreeMap::new()),
            #[cfg(feature = "odbc")]
            Self::Odbc(session) => session.describe(entity),
            #[cfg(not(feature = "odbc"))]
            Self::Never(never, _) => match *never {},
        }
    }

    /// Whether the account may change a table the entity uses. A SQLite file is opened read-only.
    pub fn may_write(&self, entity: &Entity) -> Result<bool, ReadError> {
        let _ = entity;
        match self {
            Self::Sqlite(_) => Ok(false),
            #[cfg(feature = "odbc")]
            Self::Odbc(session) => session.may_write(entity),
            #[cfg(not(feature = "odbc"))]
            Self::Never(never, _) => match *never {},
        }
    }
}
