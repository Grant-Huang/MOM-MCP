//! A query without a dialect. Names come from a validated mapping and values are always bound.

/// A bound value or a returned one. Decimals stay text, so no driver rounds them.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Integer(i64),
    /// A binary floating point column, kept apart because it may not be exact.
    Real(f64),
    Text(String),
}

/// A column of the base table (`table` 0) or of the n-th joined table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Column {
    pub table: usize,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Join {
    pub table: Vec<String>,
    /// Pairs of a column already in reach and a column of the joined table.
    pub on: Vec<(Column, String)>,
}

#[derive(Clone, Debug)]
pub enum Filter {
    Equals(Column, Cell),
    /// Rows without a value stay: only the named value is excluded.
    NotEquals(Column, Cell),
    LessThan(Column, Cell),
    AtLeast(Column, Cell),
    /// Still open, or ends after the value.
    OpenOrAfter(Column, Cell),
    IsNull(Column),
    IsNotNull(Column),
    /// Continues after the last key of the previous page.
    KeyAfter(Column, Cell),
}

#[derive(Clone, Debug)]
pub struct Select {
    /// Schema and table name, each quoted on its own.
    pub table: Vec<String>,
    pub joins: Vec<Join>,
    pub columns: Vec<Column>,
    pub filters: Vec<Filter>,
    pub order: Column,
    pub limit: usize,
}
