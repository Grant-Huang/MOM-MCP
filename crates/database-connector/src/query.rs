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
    After(Column, Cell),
    IsNull(Column),
    IsNotNull(Column),
}

#[derive(Clone, Debug)]
pub struct Select {
    /// Schema and table name, each quoted on its own.
    pub table: Vec<String>,
    pub joins: Vec<Join>,
    pub columns: Vec<Column>,
    pub filters: Vec<Filter>,
    /// Only for a read that may stop early. A complete read is sorted after it arrives, because
    /// databases tend to walk the key instead of using an index on time when both are asked for.
    pub order: Option<Column>,
    pub limit: usize,
}

/// What differs between databases when a query is written down.
pub trait Syntax {
    /// Whether the row limit stands after SELECT instead of at the end.
    fn limit_first(&self) -> bool;
    fn quote(&self, name: &str) -> String;
    /// How a selected column is returned.
    fn output(&self, column: &Column, name: String) -> String;
    /// A placeholder with the type of the column it is compared to.
    fn value(&self, column: &Column) -> String;
}

pub fn quote_table(syntax: &impl Syntax, parts: &[String]) -> String {
    let parts: Vec<_> = parts.iter().map(|part| syntax.quote(part)).collect();
    parts.join(".")
}

/// The statement and its values, in the order of the placeholders.
pub fn render(select: &Select, syntax: &impl Syntax) -> (String, Vec<Cell>) {
    let name = |column: &Column| format!("t{}.{}", column.table, syntax.quote(&column.name));
    let mut values = Vec::new();
    let mut compare = |column: &Column, operator: &str, value: &Cell| {
        values.push(value.clone());
        format!("{} {operator} {}", name(column), syntax.value(column))
    };
    let filters: Vec<_> = select
        .filters
        .iter()
        .map(|filter| match filter {
            Filter::Equals(column, value) => compare(column, "=", value),
            Filter::NotEquals(column, value) => {
                let differs = compare(column, "<>", value);
                format!("({} IS NULL OR {differs})", name(column))
            }
            Filter::LessThan(column, value) => compare(column, "<", value),
            Filter::AtLeast(column, value) => compare(column, ">=", value),
            Filter::After(column, value) => compare(column, ">", value),
            Filter::IsNull(column) => format!("{} IS NULL", name(column)),
            Filter::IsNotNull(column) => format!("{} IS NOT NULL", name(column)),
        })
        .collect();
    let mut sql = String::from("SELECT ");
    if syntax.limit_first() {
        sql += &format!("TOP ({}) ", select.limit);
    }
    let columns: Vec<_> = select
        .columns
        .iter()
        .map(|column| syntax.output(column, name(column)))
        .collect();
    sql += &format!(
        "{} FROM {} AS t0",
        columns.join(", "),
        quote_table(syntax, &select.table)
    );
    for (index, join) in select.joins.iter().enumerate() {
        let on: Vec<_> = join
            .on
            .iter()
            .map(|(near, far)| format!("{} = t{}.{}", name(near), index + 1, syntax.quote(far)))
            .collect();
        sql += &format!(
            " LEFT JOIN {} AS t{} ON {}",
            quote_table(syntax, &join.table),
            index + 1,
            on.join(" AND ")
        );
    }
    if !filters.is_empty() {
        sql += &format!(" WHERE {}", filters.join(" AND "));
    }
    if let Some(order) = &select.order {
        sql += &format!(" ORDER BY {}", name(order));
    }
    if !syntax.limit_first() {
        sql += &format!(" LIMIT {}", select.limit);
    }
    (sql, values)
}
