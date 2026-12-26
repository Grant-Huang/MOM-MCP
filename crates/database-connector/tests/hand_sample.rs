//! The hand-made sample on SQLite, and what a mapping may not leave open.
mod sample;

use std::{path::Path, time::Duration};

use mom_database_connector::{
    ReadError,
    database::Database,
    mapping::{EntityKind, Mapping},
    records::{Decimal, Source},
};
use rusqlite::Connection;
use sample::{mapping, window};
use serde_json::{Value, json};

const TABLES: &str = "
CREATE TABLE ORD(NO TEXT, PLANT TEXT, STS INTEGER, QTY REAL, DUE TEXT, DEL TEXT);
CREATE TABLE EQ(ID TEXT, PLANT TEXT, LINE TEXT);
CREATE TABLE ST(N INTEGER, PLANT TEXT, ID TEXT, CODE TEXT, T0 TEXT, T1 TEXT);
CREATE TABLE REP(ID TEXT, PLANT TEXT, T TEXT, KIND TEXT, Q NUMERIC, EQ TEXT, ORD TEXT, REV TEXT);
CREATE TABLE SYNC(PLANT TEXT, UPTO INTEGER);
";

fn parse(mapping: &Value) -> anyhow::Result<Mapping> {
    Mapping::parse(mapping.to_string().as_bytes())
}

fn open(path: &Path, mapping: &Value) -> Source {
    Source::new(
        parse(mapping).unwrap(),
        Database::sqlite(path.into(), Duration::from_secs(5)),
    )
}

/// The sample with its structure confirmed, as a person would do after `database-check`.
fn sample(mut mapping: Value) -> (tempfile::TempDir, Source) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("customer.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch(&format!("{TABLES}{}", sample::ROWS))
        .unwrap();
    let draft = open(&path, &mapping);
    sample::confirm(&mut mapping, &draft);
    let source = open(&path, &mapping);
    (folder, source)
}

#[test]
fn the_answers_worked_out_by_hand_are_met() {
    let (_folder, source) = sample(mapping());
    sample::check_work_orders(&source);
    sample::check_states(&source);
    sample::check_output(&source);
}

#[test]
fn a_join_that_finds_two_partners_is_refused_instead_of_counted_twice() {
    // Both plants have an order W-1. Joining on the number alone doubles every report.
    let mut wrong = mapping();
    wrong["entities"]["output"]["joins"] =
        json!([{"as": "o", "table": "ORD", "on": [["ORD", "NO"]]}]);
    let (_folder, source) = sample(wrong.clone());
    let result = source.read().unwrap().output(&window());
    assert_eq!(result.err(), Some(ReadError::InvalidData));

    wrong["entities"]["output"]["joins"][0]["on"] = json!([["ORD", "NO"], ["PLANT", "PLANT"]]);
    wrong["entities"]["output"]["scope"] = json!({"column": "o.PLANT", "value": "P01"});
    let (_folder, source) = sample(wrong);
    assert_eq!(source.read().unwrap().output(&window()).unwrap().len(), 10);
}

#[test]
fn a_changed_or_missing_database_stops_the_read() {
    let (folder, source) = sample(mapping());
    let path = folder.path().join("customer.sqlite");
    let change = |sql: &str| Connection::open(&path).unwrap().execute_batch(sql).unwrap();
    change("ALTER TABLE EQ ADD COLUMN NOTE TEXT");
    assert!(
        source.read().unwrap().equipment().is_ok(),
        "unused columns may change"
    );
    change("ALTER TABLE EQ RENAME COLUMN LINE TO LINE2");
    let error = source.read().unwrap().equipment().err();
    assert_eq!(error, Some(ReadError::SchemaChanged));
    assert!(
        source.read().unwrap().work_orders(None, 1).is_ok(),
        "other entities still work"
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(source.read().err(), Some(ReadError::Unavailable));
}

#[test]
fn an_unconfirmed_structure_is_not_read() {
    let (folder, _) = sample(mapping());
    let source = open(&folder.path().join("customer.sqlite"), &mapping());
    let error = source.read().unwrap().equipment().err();
    assert_eq!(error, Some(ReadError::SchemaChanged));
    assert!(source.has(EntityKind::Equipment));
}

#[test]
fn a_mapping_that_leaves_something_open_is_refused() {
    let refused = |pointer: &str, value: Value| {
        let mut wrong = mapping();
        let (parent, name) = pointer.rsplit_once('/').unwrap();
        wrong.pointer_mut(parent).unwrap()[name] = value;
        assert!(parse(&wrong).is_err(), "{pointer}");
    };
    assert!(parse(&mapping()).is_ok());
    refused("/scope", Value::Null);
    refused("/access/single_site", json!(false));
    refused("/access/select_only_account", json!(false));
    refused("/access/same_visibility_for_all_users", json!(false));
    refused("/access/record", json!(" "));
    refused("/sql", json!("SELECT 1"));
    refused("/entities/equipment/sql", json!("SELECT 1"));
    refused("/entities/equipment/from", json!("EQ\" WHERE 1=1 --"));
    refused(
        "/entities/equipment/fields/line_id/column",
        json!("LINE\", (SELECT 1) \""),
    );
    refused(
        "/entities/equipment/fields/line_id/column",
        json!("other.LINE"),
    );
    refused(
        "/entities/equipment/fields/colour",
        json!({"column": "LINE"}),
    );
    refused("/entities/work_order/fields/due_at/zone", Value::Null);
    refused("/entities/work_order/fields/status/codes/20", json!("busy"));
    refused(
        "/entities/work_order/fields/planned_quantity/unit",
        Value::Null,
    );
    refused(
        "/entities/output/fields/good_quantity",
        json!({"column": "Q", "type": "decimal", "unit": "each"}),
    );
}

#[test]
fn decimals_add_up_exactly() {
    let number = |text: &str| Decimal::parse(text).unwrap();
    assert_eq!(number("0.1") + number("0.2"), number("0.3"));
    assert_eq!(number("-1.50").to_string(), "-1.5");
    assert_eq!(number("7.0").json(), json!(7));
    for wrong in ["", "1e3", "1,5", "+1", "0.1234567891", "-"] {
        assert!(Decimal::parse(wrong).is_none(), "{wrong}");
    }
}
