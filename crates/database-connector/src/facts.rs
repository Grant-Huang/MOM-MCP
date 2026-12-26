//! Metrics from standard records. No customer-specific rule belongs here.
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
};

use chrono::TimeDelta;

use crate::{
    ReadError,
    records::{Decimal, Gaps, Instant, Moment, OutputRow, StateRow, count},
};

pub const NO_STATE: &str = "STATE_EVIDENCE_UNAVAILABLE";
pub const UNMAPPED_STATE: &str = "STATE_CODE_UNMAPPED";
pub const STATE_CONFLICT: &str = "STATE_EVIDENCE_CONFLICT";

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Known(String),
    /// No state can be stated, and why. The source's own code is kept when there is one.
    Gap(&'static str, Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start: Instant,
    /// `None` while the state still holds at the snapshot.
    pub end: Option<Instant>,
    pub status: Status,
}

impl Segment {
    /// Minutes inside the window, up to the snapshot for a state that still holds.
    pub fn minutes(&self, window: &Range<Instant>, snapshot: Instant) -> f64 {
        let end = self.end.unwrap_or(snapshot).min(window.end);
        let span = end - self.start.max(window.start);
        span.num_milliseconds().max(0) as f64 / 60_000.0
    }
}

struct Span {
    start: Instant,
    end: Option<Instant>,
    status: Status,
}

/// State history by equipment. Rows without a usable time are counted, not placed.
pub struct History {
    spans: HashMap<String, Vec<Span>>,
    pub gaps: Gaps,
}

impl History {
    pub fn new(rows: Vec<StateRow>, window: &Range<Instant>, snapshot: Instant) -> Self {
        let mut history = Self {
            spans: HashMap::new(),
            gaps: Gaps::new(),
        };
        for row in rows {
            let end = match row.end {
                Moment::Missing => Ok(None),
                end => end.known().map(Some).ok_or(end),
            };
            let (Some(start), Ok(end)) = (row.start.known(), end) else {
                let issue = [row.start, row.end].into_iter().find_map(|at| {
                    // An open end is not an issue.
                    at.issue()
                        .filter(|_| at != Moment::Missing || at == row.start)
                });
                if touches(&[row.start, row.end], window) {
                    count(&mut history.gaps, issue.unwrap_or("TIME_INVALID"));
                }
                continue;
            };
            // What happens after the snapshot has not happened yet.
            let end = end.filter(|&end| end <= snapshot);
            if start > snapshot || start >= window.end || end.is_some_and(|end| end <= window.start)
            {
                continue;
            }
            let Some(equipment) = row.equipment else {
                count(&mut history.gaps, "EQUIPMENT_MISSING");
                continue;
            };
            if end.is_some_and(|end| end < start) {
                count(&mut history.gaps, "TIME_ORDER_INVALID");
                continue;
            }
            let status = match row.state.value {
                Some(state) => Status::Known(state),
                None if row.state.source.is_some() => Status::Gap(UNMAPPED_STATE, row.state.source),
                None => Status::Gap(NO_STATE, None),
            };
            history
                .spans
                .entry(equipment)
                .or_default()
                .push(Span { start, end, status });
        }
        history
    }

    /// Counts states of equipment that the list does not contain.
    pub fn count_unknown(&mut self, known: impl Fn(&str) -> bool) {
        let unknown = self.spans.keys().filter(|id| !known(id)).count() as u64;
        if unknown > 0 {
            self.gaps.insert("EQUIPMENT_UNKNOWN", unknown);
        }
    }

    /// Covers the window without holes or overlaps. States keep the bounds the source gave them.
    pub fn segments(
        &self,
        equipment: &str,
        window: &Range<Instant>,
        snapshot: Instant,
    ) -> Vec<Segment> {
        let limit = window.end.min(snapshot);
        let spans = self.spans.get(equipment).map_or(&[][..], Vec::as_slice);
        let mut bounds = vec![window.start, limit];
        for span in spans {
            bounds.extend([Some(span.start), span.end].into_iter().flatten());
        }
        bounds.retain(|at| (window.start..=limit).contains(at));
        bounds.sort_unstable();
        bounds.dedup();
        let mut segments: Vec<Segment> = Vec::new();
        for pair in bounds.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let covering: Vec<&Span> = spans
                .iter()
                .filter(|span| span.start <= start && span.end.is_none_or(|until| until >= end))
                .collect();
            let mut segment = Segment {
                start,
                end: Some(end),
                status: Status::Gap(NO_STATE, None),
            };
            if let Some((first, rest)) = covering.split_first() {
                if rest.iter().all(|span| span.status == first.status) {
                    segment.status = first.status.clone();
                    if matches!(segment.status, Status::Known(_)) {
                        // The window cuts the view, not the state.
                        if start == window.start {
                            segment.start = covering.iter().map(|span| span.start).min().unwrap();
                        }
                        if end == limit {
                            segment.end = covering
                                .iter()
                                .map(|span| span.end)
                                .reduce(|a, b| a.zip(b).map(|(a, b)| a.max(b)))
                                .unwrap();
                        }
                    }
                } else {
                    segment.status = Status::Gap(STATE_CONFLICT, None);
                }
            }
            match segments.last_mut() {
                Some(last) if last.status == segment.status => last.end = segment.end,
                _ => segments.push(segment),
            }
        }
        segments
    }

    /// The state that still holds at the snapshot. Nothing is derived from older states.
    pub fn current(&self, equipment: &str, snapshot: Instant) -> Option<String> {
        let mut open = self
            .spans
            .get(equipment)?
            .iter()
            .filter(|span| span.end.is_none());
        let first = open.next()?;
        match &first.status {
            Status::Known(state) if open.all(|span| span.status == first.status) => {
                (first.start <= snapshot).then(|| state.clone())
            }
            _ => None,
        }
    }
}

/// Whether a row without an exact time may still belong to the window.
fn touches(moments: &[Moment], window: &Range<Instant>) -> bool {
    moments.iter().any(|moment| match moment {
        Moment::Repeated(both) => both.iter().any(|at| window.contains(at)),
        Moment::At(at) => window.contains(at),
        // A missing or unreadable time could be any time.
        _ => true,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quantities {
    pub good: Decimal,
    pub scrap: Decimal,
}

impl Quantities {
    fn add(&mut self, other: Self) {
        self.good = self.good + other.good;
        self.scrap = self.scrap + other.scrap;
    }
}

#[derive(Default)]
pub struct Totals {
    pub total: Quantities,
    /// By position from the start of the window.
    pub buckets: Vec<Quantities>,
    pub by_equipment: BTreeMap<String, Quantities>,
    /// Records that name no equipment. Their quantity is only in the totals.
    pub without_equipment: u64,
    pub records: u64,
    /// Records in the window that were taken back, fully or in part.
    pub reversed: u64,
    pub gaps: Gaps,
}

/// Net output of the records whose own time lies in the window. A reversal corrects the record it
/// names, whenever it was entered, so a window does not change its meaning with the entry date.
pub fn output(
    rows: Vec<OutputRow>,
    window: &Range<Instant>,
    bucket: TimeDelta,
) -> Result<Totals, ReadError> {
    let width = bucket.num_milliseconds();
    let span = (window.end - window.start).num_milliseconds();
    let mut totals = Totals {
        buckets: vec![Quantities::default(); (span as u64).div_ceil(width as u64) as usize],
        ..Totals::default()
    };
    // Amount taken back by record. `None` takes back everything.
    let mut reversals: HashMap<String, Option<Decimal>> = HashMap::new();
    let mut originals = Vec::new();
    for row in rows {
        let Some(target) = &row.reverses else {
            originals.push(row);
            continue;
        };
        let amount = row
            .quantity
            .or_else(|| {
                (row.good.is_some() || row.scrap.is_some()).then(|| {
                    row.good.unwrap_or_default().abs() + row.scrap.unwrap_or_default().abs()
                })
            })
            .map(Decimal::abs);
        reversals
            .entry(target.clone())
            .and_modify(|sum| *sum = sum.zip(amount).map(|(a, b)| a + b))
            .or_insert(amount);
    }
    for row in originals {
        let Some(at) = row.at.known() else {
            if touches(&[row.at], window) {
                count(&mut totals.gaps, row.at.issue().unwrap_or("TIME_INVALID"));
            }
            continue;
        };
        if !window.contains(&at) {
            continue;
        }
        if let Some(issue) = row.issue {
            count(&mut totals.gaps, issue);
            continue;
        }
        let mut net = Quantities {
            good: row.good.unwrap_or_default(),
            scrap: row.scrap.unwrap_or_default(),
        };
        if let Some(amount) = reversals.get(&row.key) {
            totals.reversed += 1;
            net = match amount {
                None => Quantities::default(),
                Some(amount) => take_back(net, *amount)?,
            };
        }
        totals.records += 1;
        totals.total.add(net);
        totals.buckets[((at - window.start).num_milliseconds() / width) as usize].add(net);
        match row.equipment {
            Some(equipment) => totals.by_equipment.entry(equipment).or_default().add(net),
            None => totals.without_equipment += 1,
        }
    }
    Ok(totals)
}

fn take_back(from: Quantities, amount: Decimal) -> Result<Quantities, ReadError> {
    let zero = Decimal::default();
    if amount == from.good + from.scrap {
        return Ok(Quantities::default());
    }
    // A part can only be attributed when the record holds a single kind.
    let part = match (from.good > zero, from.scrap > zero) {
        (true, false) if amount < from.good => Quantities {
            good: from.good - amount,
            scrap: zero,
        },
        (false, true) if amount < from.scrap => Quantities {
            good: zero,
            scrap: from.scrap - amount,
        },
        _ => return Err(ReadError::InvalidData),
    };
    Ok(part)
}
