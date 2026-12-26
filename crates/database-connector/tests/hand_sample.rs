//! A small database whose answers were worked out by hand, not by the exporter or the mapping.
//!
//! The window is 2026-11-01 00:00 -07:00 to 04:00 -08:00 in Vancouver. The clock is set back at
//! 02:00, so the window lasts five hours and 01:30 happens twice.
use std::{ops::Range, path::Path, time::Duration};

use chrono::{DateTime, TimeDelta};
use mom_database_connector::{
    ReadError,
    facts::{self, History, NO_STATE, STATE_CONFLICT, Status, UNMAPPED_STATE},
    mapping::{EntityKind, Mapping},
    records::{Decimal, Instant, Moment, Source},
    sqlite::Sqlite,
};
use rusqlite::Connection;
use serde_json::{Value, json};

const DATA: &str = "
CREATE TABLE ORD(NO TEXT, PLANT TEXT, STS INTEGER, QTY REAL, DUE TEXT, DEL TEXT);
INSERT INTO ORD VALUES
 ('W-1','P01',20,12.5,'2026-11-01 01:30:00',NULL), ('W-2','P01',77,3,NULL,'N'),
 ('W-3','P01',90,1,'2026-03-08 02:30:00','N'), ('W-4','P01',20,1,'2026-11-02 08:00:00','Y'),
 ('W-1','P02',90,999,'2026-11-02 08:00:00','N');
CREATE TABLE EQ(ID TEXT, PLANT TEXT, LINE TEXT);
INSERT INTO EQ VALUES ('M-1','P01','L1'), ('M-2','P01',NULL), ('M-1','P02','L9');
CREATE TABLE ST(N INTEGER, PLANT TEXT, ID TEXT, CODE TEXT, T0 TEXT, T1 TEXT);
INSERT INTO ST VALUES
 (1,'P01','M-1','R','2026-10-31 23:00:00','2026-11-01 00:30:00'),
 (2,'P01','M-1','F','2026-11-01 00:30:00','2026-11-01 03:00:00'),
 (3,'P01','M-1','I','2026-11-01 03:00:00',NULL),
 (4,'P01','M-2','XX','2026-11-01 00:00:00','2026-11-01 02:30:00'),
 (5,'P01','M-2','R','2026-11-01 01:30:00','2026-11-01 02:45:00'),
 (6,'P01','M-2','M','2026-11-01 03:00:00','2026-11-01 04:00:00'),
 (7,'P01','M-2','R','2026-11-01 03:30:00',NULL),
 (8,'P01','GHOST','R','2026-11-01 03:00:00',NULL),
 (9,'P02','M-1','F','2026-10-31 00:00:00',NULL);
CREATE TABLE REP(ID TEXT, PLANT TEXT, T TEXT, KIND TEXT, Q NUMERIC, EQ TEXT, ORD TEXT, REV TEXT);
INSERT INTO REP VALUES
 ('r1','P01','2026-11-01 00:15:00','G',10,'M-1','W-1',NULL),
 ('r2','P01','2026-11-01 01:30:00','G',5,'M-1','W-1',NULL),
 ('r3','P01','2026-11-01 03:00:00','S',2.5,'M-1','W-1',NULL),
 ('r4','P01','2026-11-01 03:30:00','G',7,'M-2','W-1',NULL),
 ('r5','P01','2026-11-05 09:00:00','G',-7,'M-2','W-1','r4'),
 ('r6','P01','2026-11-01 03:40:00','G',8,'M-2','W-1',NULL),
 ('r7','P01','2026-11-01 03:50:00','G',-3,'M-2','W-1','r6'),
 ('r8','P01','2026-11-01 03:45:00','Z',4,'M-2','W-1',NULL),
 ('r9','P02','2026-11-01 03:00:00','G',100,'M-1','W-1',NULL),
 ('ra','P01','2026-11-01 04:00:00','G',50,'M-1','W-1',NULL),
 ('rb','P01',NULL,'G',60,'M-1','W-1',NULL);
CREATE TABLE SYNC(PLANT TEXT, UPTO INTEGER);
INSERT INTO SYNC VALUES ('P01',1793534400), ('P02',1793534999);
";

fn mapping() -> Value {
    let time =
        |column: &str| json!({"column":column,"type":"local_datetime","zone":"America/Vancouver"});
    json!({
        "mapping_version": "hand-v1", "source_label": "手算样本（模拟数据）",
        "site": {"id": "SITE-H", "timezone": "America/Vancouver"},
        "access": {"single_site": true, "select_only_account": true,
            "same_visibility_for_all_users": true, "record": "test"},
        "scope": {"column": "PLANT", "value": "P01"},
        "entities": {
            "work_order": {"from": "ORD", "key": "NO", "exclude": [{"column": "DEL", "equals": "Y"}],
                "fields": {"number": {"column": "NO"},
                    "status": {"column": "STS", "codes": {"20": "running", "90": "complete"}},
                    "planned_quantity": {"column": "QTY", "type": "decimal", "unit": "each"},
                    "due_at": time("DUE")}},
            "equipment": {"from": "EQ", "key": "ID",
                "fields": {"equipment_id": {"column": "ID"}, "line_id": {"column": "LINE"}}},
            "equipment_state": {"from": "ST", "key": "N",
                "fields": {"equipment_id": {"column": "ID"},
                    "state": {"column": "CODE",
                        "codes": {"R": "running", "F": "fault", "I": "idle", "M": "repair"}},
                    "start_at": time("T0"), "end_at": time("T1")}},
            "output": {"from": "REP", "key": "ID",
                "fields": {"at": time("T"), "equipment_id": {"column": "EQ"}, "reverses": {"column": "REV"},
                    "quantity": {"column": "Q", "type": "decimal", "unit": "each"},
                    "disposition": {"column": "KIND", "codes": {"G": "good", "S": "scrap"}}}},
            "cutoff": {"from": "SYNC", "key": "PLANT",
                "fields": {"as_of": {"column": "UPTO", "type": "epoch_seconds"}}}
        }
    })
}

fn at(text: &str) -> Instant {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

fn window() -> Range<Instant> {
    at("2026-11-01T00:00:00-07:00")..at("2026-11-01T04:00:00-08:00")
}

fn parse(mapping: &Value) -> anyhow::Result<Mapping> {
    Mapping::parse(mapping.to_string().as_bytes())
}

fn open(path: &Path, mapping: &Value) -> Source {
    Source::new(
        parse(mapping).unwrap(),
        Sqlite::new(path.into(), Duration::from_secs(5)),
    )
}

/// The sample with its structure confirmed, as a person would do after `database-check`.
fn sample(mut mapping: Value) -> (tempfile::TempDir, Source) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("customer.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch(DATA)
        .unwrap();
    let draft = open(&path, &mapping);
    for &kind in draft.mapping.entities.keys() {
        mapping["entities"][kind.name()]["confirmed_schema"] =
            json!(draft.schema_digest(kind).unwrap());
    }
    let source = open(&path, &mapping);
    (folder, source)
}

#[test]
fn work_orders_keep_unregistered_codes_and_impossible_times_apart() {
    let (_folder, source) = sample(mapping());
    let (orders, more) = source.read().unwrap().work_orders(None, 10).unwrap();
    assert!(!more);
    let numbers: Vec<_> = orders.iter().map(|order| order.number.as_str()).collect();
    assert_eq!(
        numbers,
        ["W-1", "W-2", "W-3"],
        "deleted and other plants stay out"
    );
    assert_eq!(orders[0].status.value.as_deref(), Some("running"));
    assert_eq!(orders[0].planned_quantity, Decimal::parse("12.5"));
    assert_eq!(orders[0].due_at.issue(), Some("LOCAL_TIME_AMBIGUOUS"));
    assert_eq!(orders[1].status.value, None);
    assert_eq!(orders[1].status.source.as_deref(), Some("77"));
    assert_eq!(orders[1].status.issue(), Some("unmapped"));
    assert_eq!(orders[1].due_at, Moment::Missing);
    assert_eq!(orders[2].due_at, Moment::Skipped);

    let read = source.read().unwrap();
    let (first, more) = read.work_orders(None, 2).unwrap();
    assert_eq!((first.len(), more), (2, true));
    assert_eq!(read.work_orders(Some("W-1"), 1).unwrap().0.len(), 1);
    for hostile in ["W-1' OR '1'='1", "W-1\" OR 1=1 --", "W-4"] {
        assert!(read.work_orders(Some(hostile), 5).unwrap().0.is_empty());
    }
}

#[test]
fn states_cover_the_repeated_hour_and_show_every_gap() {
    let (_folder, source) = sample(mapping());
    let read = source.read().unwrap();
    let snapshot = read.cutoff().unwrap().unwrap();
    assert_eq!(snapshot, window().end);
    let loaded = window().start..snapshot + TimeDelta::seconds(1);
    let mut history = History::new(read.states(&loaded).unwrap(), &loaded, snapshot);
    history.count_unknown(|id| ["M-1", "M-2"].contains(&id));
    let view = |id: &str| {
        history
            .segments(id, &window(), snapshot)
            .into_iter()
            .map(|part| (part.minutes(&window(), snapshot), part))
            .collect::<Vec<_>>()
    };
    let known = |state: &str| Status::Known(state.into());

    let first = view("M-1");
    let states: Vec<_> = first
        .iter()
        .map(|(n, part)| (*n, part.status.clone()))
        .collect();
    assert_eq!(
        states,
        [
            (30.0, known("running")),
            (210.0, known("fault")),
            (60.0, known("idle"))
        ]
    );
    assert_eq!(
        first[0].1.start,
        at("2026-10-31T23:00:00-07:00"),
        "the window does not cut a state"
    );
    assert_eq!(first[2].1.end, None);

    let states: Vec<_> = view("M-2")
        .into_iter()
        .map(|(n, part)| (n, part.status))
        .collect();
    assert_eq!(
        states,
        [
            (210.0, Status::Gap(UNMAPPED_STATE, Some("XX".into()))),
            (30.0, Status::Gap(NO_STATE, None)),
            (30.0, known("repair")),
            (30.0, Status::Gap(STATE_CONFLICT, None)),
        ]
    );
    assert_eq!(history.current("M-1", snapshot).as_deref(), Some("idle"));
    assert_eq!(history.current("M-2", snapshot).as_deref(), Some("running"));
    let gaps: Vec<_> = history.gaps.into_iter().collect();
    assert_eq!(
        gaps,
        [("EQUIPMENT_UNKNOWN", 1), ("LOCAL_TIME_AMBIGUOUS", 1)]
    );
}

#[test]
fn output_takes_back_reversals_and_counts_what_it_cannot_place() {
    let (_folder, source) = sample(mapping());
    let rows = source.read().unwrap().output(&window()).unwrap();
    let totals = facts::output(rows, &window(), TimeDelta::hours(1)).unwrap();
    let number = |text: &str| Decimal::parse(text).unwrap();
    // 10 + (7 - 7) + (8 - 3); the reversal of r4 was entered four days later.
    assert_eq!(totals.total.good, number("15"));
    assert_eq!(totals.total.scrap, number("2.5"));
    assert_eq!((totals.records, totals.reversed), (4, 2));
    // Five hours pass, although the clock only moves from 00:00 to 04:00.
    let good: Vec<_> = totals
        .buckets
        .iter()
        .map(|sum| sum.good.to_string())
        .collect();
    assert_eq!(good, ["10", "0", "0", "0", "5"]);
    assert_eq!(totals.by_equipment["M-1"].good, number("10"));
    let gaps: Vec<_> = totals.gaps.into_iter().collect();
    let expected = [
        ("DISPOSITION_UNMAPPED", 1),
        ("LOCAL_TIME_AMBIGUOUS", 1),
        ("TIME_MISSING", 1),
    ];
    assert_eq!(gaps, expected);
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
