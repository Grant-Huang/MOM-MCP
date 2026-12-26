//! A small database whose answers were worked out by hand, not by the exporter or the mapping.
//! Every supported database gets the same rows and has to give the same answers.
//!
//! The window is 2026-11-01 00:00 -07:00 to 04:00 -08:00 in Vancouver. The clock is set back at
//! 02:00, so the window lasts five hours and 01:30 happens twice.
use std::ops::Range;

use chrono::{DateTime, TimeDelta};
use mom_database_connector::{
    facts::{self, History, NO_STATE, STATE_CONFLICT, Status, UNMAPPED_STATE},
    records::{Decimal, Instant, Moment, Source},
};
use serde_json::{Value, json};

pub const ROWS: &str = "
INSERT INTO ORD VALUES
 ('W-1','P01',20,12.5,'2026-11-01 01:30:00',NULL), ('W-2','P01',77,3,NULL,'N'),
 ('W-3','P01',90,1,'2026-03-08 02:30:00','N'), ('W-4','P01',20,1,'2026-11-02 08:00:00','Y'),
 ('W-1','P02',90,999,'2026-11-02 08:00:00','N');
INSERT INTO EQ VALUES ('M-1','P01','L1'), ('M-2','P01',NULL), ('M-1','P02','L9');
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
INSERT INTO SYNC VALUES ('P01',1793534400), ('P02',1793534999);
";

pub fn mapping() -> Value {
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

pub fn at(text: &str) -> Instant {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

pub fn window() -> Range<Instant> {
    at("2026-11-01T00:00:00-07:00")..at("2026-11-01T04:00:00-08:00")
}

/// Unregistered codes and impossible times stay apart from known ones.
pub fn check_work_orders(source: &Source) {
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

/// States cover the repeated hour and show every gap.
pub fn check_states(source: &Source) {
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

/// Reversals are taken back, and what cannot be placed is counted.
pub fn check_output(source: &Source) {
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

/// Confirms the structure of every entity, as a person would do after `database-check`.
pub fn confirm(mapping: &mut Value, draft: &Source) {
    for &kind in draft.mapping.entities.keys() {
        mapping["entities"][kind.name()]["confirmed_schema"] =
            json!(draft.schema_digest(kind).unwrap());
    }
}
