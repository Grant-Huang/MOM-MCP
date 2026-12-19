use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_STEP_EVENTS: usize = 100;
pub const MAX_STEP_MINUTES: u64 = 10_080;
const MAX_EVENTS: usize = 10_000;
const MAX_SAME_TICK: usize = 16;
const MAX_NORMAL_ATTEMPTS: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "distribution", rename_all = "snake_case", deny_unknown_fields)]
pub enum Delay {
    Exponential {
        mean_minutes: f64,
    },
    Uniform {
        min_minutes: f64,
        max_minutes: f64,
    },
    TruncatedNormal {
        mean_minutes: f64,
        standard_deviation_minutes: f64,
        min_minutes: f64,
    },
}

impl Delay {
    pub fn valid(&self) -> bool {
        let positive =
            |value: f64| value.is_finite() && value > 0.0 && value <= MAX_STEP_MINUTES as f64;
        match *self {
            Self::Exponential { mean_minutes } => positive(mean_minutes),
            Self::Uniform {
                min_minutes,
                max_minutes,
            } => positive(min_minutes) && positive(max_minutes) && min_minutes < max_minutes,
            Self::TruncatedNormal {
                mean_minutes,
                standard_deviation_minutes,
                min_minutes,
            } => {
                positive(mean_minutes)
                    && positive(standard_deviation_minutes)
                    && positive(min_minutes)
                    && min_minutes <= mean_minutes
            }
        }
    }

    fn sample(&self, mut uniform: impl FnMut() -> f64) -> Result<u64, &'static str> {
        let minutes = match *self {
            Self::Exponential { mean_minutes } => -uniform().ln() * mean_minutes,
            Self::Uniform {
                min_minutes,
                max_minutes,
            } => min_minutes + uniform() * (max_minutes - min_minutes),
            Self::TruncatedNormal {
                mean_minutes,
                standard_deviation_minutes,
                min_minutes,
            } => {
                let lower = min_minutes.max(mean_minutes - 3.0 * standard_deviation_minutes);
                let mut accepted = None;
                // Each attempt, including a rejection, advances the stream twice.
                for _ in 0..MAX_NORMAL_ATTEMPTS {
                    let radius = (-2.0 * uniform().ln()).sqrt();
                    let angle = std::f64::consts::TAU * uniform();
                    let candidate =
                        mean_minutes + standard_deviation_minutes * (radius * angle.cos());
                    if candidate >= lower {
                        accepted = Some(candidate);
                        break;
                    }
                }
                accepted.ok_or("DELAY_SAMPLE_LIMIT")?
            }
        };
        // Positive delays round upward to whole minutes.
        Ok(minutes.ceil().clamp(1.0, u64::MAX as f64) as u64)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub event: String,
    pub delay: Delay,
    #[serde(default = "repeat_by_default")]
    pub repeat: bool,
}

fn repeat_by_default() -> bool {
    true
}

pub enum Candidate {
    Immediate {
        kind: String,
        payload: Value,
    },
    /// Schedule a fact at a deterministic offset from the current DES clock.
    After {
        kind: String,
        minutes: u64,
        payload: Value,
    },
    Delayed {
        kind: String,
        stream: String,
        delay: Delay,
        payload: Value,
    },
}

pub trait Model {
    fn initial(&self) -> Vec<Candidate>;
    fn on_event(&self, event: &mut Event) -> Vec<Candidate>;
    fn intervention(&self, action: &str) -> Option<Intervention>;
    fn diagnosis(&self) -> Value;
}

pub struct Intervention {
    pub cancel: Vec<String>,
    pub schedule: Vec<Candidate>,
}

#[derive(Deserialize, Serialize)]
struct Pending {
    due: u64,
    sequence: u64,
    kind: String,
    payload: Value,
    rule: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Event {
    pub cursor: usize,
    pub minute: u64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Deserialize, Serialize)]
pub struct Timeline {
    pub clock: u64,
    seed: u64,
    sequence: u64,
    draws: BTreeMap<String, u64>,
    pending: Vec<Pending>,
    #[serde(default, skip_serializing_if = "zero_cursor")]
    archived_cursor: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archived_last_tick: Option<(u64, usize)>,
    pub events: Vec<Event>,
}

fn zero_cursor(cursor: &usize) -> bool {
    *cursor == 0
}

impl Timeline {
    pub fn new(seed: u64, rules: &[Rule], model: &dyn Model) -> Result<Self, &'static str> {
        let mut timeline = Self {
            clock: 0,
            seed,
            sequence: 0,
            draws: BTreeMap::new(),
            pending: vec![],
            archived_cursor: 0,
            archived_last_tick: None,
            events: vec![],
        };
        for (index, rule) in rules.iter().enumerate() {
            timeline.schedule_rule(index, rule)?;
        }
        timeline.schedule_all(model.initial())?;
        Ok(timeline)
    }

    pub fn event_cursor(&self) -> usize {
        self.archived_cursor + self.events.len()
    }

    /// Put a complete external archive back into the resident timeline.
    /// Continuation needs the original cursors; the archive itself stays unchanged.
    pub fn restore_archived_events(&mut self, events: Vec<Event>) -> Result<(), &'static str> {
        if self.archived_cursor == 0 {
            return if self.events == events {
                Ok(())
            } else {
                Err("ARCHIVE_MISMATCH")
            };
        }
        if !self.events.is_empty()
            || events.len() != self.archived_cursor
            || events
                .iter()
                .enumerate()
                .any(|(index, event)| event.cursor != index + 1)
        {
            return Err("ARCHIVE_MISMATCH");
        }
        if events.len() > MAX_EVENTS {
            return Err("EVENT_HISTORY_LIMIT");
        }
        self.events = events;
        self.archived_cursor = 0;
        self.archived_last_tick = None;
        Ok(())
    }

    /// Move committed events to an external archive without resetting event identity.
    pub fn archive_events(&mut self) -> Vec<Event> {
        if let Some(last) = self.events.last() {
            self.archived_last_tick = Some((last.minute, self.events_at_tail(last.minute)));
        }
        self.archived_cursor = self.event_cursor();
        std::mem::take(&mut self.events)
    }

    fn events_at_tail(&self, minute: u64) -> usize {
        self.events
            .iter()
            .rev()
            .take_while(|event| event.minute == minute)
            .count()
            + self
                .archived_last_tick
                .filter(|(last, _)| *last == minute)
                .map_or(0, |(_, count)| count)
    }

    pub fn next_event_minute(&self) -> Option<u64> {
        self.pending.iter().map(|event| event.due).min()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    fn random(&mut self, stream: &str) -> f64 {
        let hash = stream.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        let draw = self.draws.entry(stream.into()).or_default();
        *draw += 1;
        let mut value = self.seed ^ hash ^ draw.wrapping_mul(0x9e3779b97f4a7c15);
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^= value >> 31;
        (((value >> 12) as f64) + 0.5) / ((1_u64 << 52) as f64)
    }

    fn push(&mut self, delay: u64, kind: String, payload: Value, rule: Option<usize>) {
        self.sequence += 1;
        self.pending.push(Pending {
            due: self.clock.saturating_add(delay),
            sequence: self.sequence,
            kind,
            payload,
            rule,
        });
    }

    fn schedule_rule(&mut self, index: usize, rule: &Rule) -> Result<(), &'static str> {
        let stream = format!("rule:{index}:{}", rule.event);
        let delay = rule.delay.sample(|| self.random(&stream))?;
        self.push(delay, rule.event.clone(), Value::Null, Some(index));
        Ok(())
    }

    /// Sample a delay from the named model stream, preserving its draw count in snapshots.
    pub fn sample_model_delay(&mut self, stream: &str, delay: &Delay) -> Result<u64, &'static str> {
        let stream = format!("model:{stream}");
        delay.sample(|| self.random(&stream))
    }

    fn schedule_all(&mut self, candidates: Vec<Candidate>) -> Result<(), &'static str> {
        for item in candidates {
            match item {
                Candidate::Immediate { kind, payload } => self.push(0, kind, payload, None),
                Candidate::After {
                    kind,
                    minutes,
                    payload,
                } => {
                    self.push(minutes, kind, payload, None);
                }
                Candidate::Delayed {
                    kind,
                    stream,
                    delay,
                    payload,
                } => {
                    let minutes = self.sample_model_delay(&stream, &delay)?;
                    self.push(minutes, kind, payload, None);
                }
            }
        }
        Ok(())
    }

    pub fn apply(&mut self, intervention: Intervention) -> Result<(), &'static str> {
        self.pending
            .retain(|event| event.rule.is_some() || !intervention.cancel.contains(&event.kind));
        self.schedule_all(intervention.schedule)
    }

    /// Record a committed observation at the current clock without scheduling model work.
    pub fn record_observation(&mut self, kind: &str, payload: Value) -> Result<(), &'static str> {
        if self.events.len() >= MAX_EVENTS {
            return Err("EVENT_HISTORY_LIMIT");
        }
        self.events.push(Event {
            cursor: self.event_cursor() + 1,
            minute: self.clock,
            kind: kind.into(),
            payload,
        });
        Ok(())
    }

    pub fn advance(
        &mut self,
        event_budget: usize,
        minutes: Option<u64>,
        rules: &[Rule],
        model: &dyn Model,
    ) -> Result<&'static str, &'static str> {
        let until = minutes.map(|minutes| self.clock.saturating_add(minutes));
        for _ in 0..event_budget {
            if self.events.len() >= MAX_EVENTS {
                return Ok("history_limit");
            }
            let next = self
                .pending
                .iter()
                .enumerate()
                .min_by_key(|(_, event)| (event.due, event.sequence));
            let Some((index, pending)) = next else {
                return Ok("queue_empty");
            };
            if let Some(until) = until.filter(|until| pending.due > *until) {
                self.clock = until;
                return Ok("time_budget");
            }
            if self.events_at_tail(pending.due) >= MAX_SAME_TICK {
                return Ok("same_tick_limit");
            }
            let pending = self.pending.swap_remove(index);
            self.clock = pending.due;
            let mut event = Event {
                cursor: self.event_cursor() + 1,
                minute: self.clock,
                kind: pending.kind,
                payload: pending.payload,
            };
            if let Some(index) = pending.rule {
                if rules[index].repeat {
                    self.schedule_rule(index, &rules[index])?;
                }
            } else {
                self.schedule_all(model.on_event(&mut event))?;
            }
            self.events.push(event);
        }
        Ok("event_budget")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EmptyModel;

    impl Model for EmptyModel {
        fn initial(&self) -> Vec<Candidate> {
            vec![]
        }
        fn on_event(&self, _: &mut Event) -> Vec<Candidate> {
            vec![]
        }
        fn intervention(&self, _: &str) -> Option<Intervention> {
            None
        }
        fn diagnosis(&self) -> Value {
            Value::Null
        }
    }

    #[test]
    fn archived_timeline_preserves_cursor_and_same_minute_event_budget() {
        let mut timeline = Timeline::new(42, &[], &EmptyModel).unwrap();
        for _ in 0..MAX_SAME_TICK {
            timeline
                .record_observation("observation", Value::Null)
                .unwrap();
        }
        let events = timeline.archive_events();
        assert_eq!(events.last().unwrap().cursor, MAX_SAME_TICK);
        let mut restored: Timeline =
            serde_json::from_value(serde_json::to_value(timeline).unwrap()).unwrap();
        restored.push(0, "same-minute".into(), Value::Null, None);
        assert_eq!(
            restored.advance(1, Some(1), &[], &EmptyModel),
            Ok("same_tick_limit")
        );
        assert_eq!(restored.event_cursor(), MAX_SAME_TICK);
        restored.pending.clear();
        restored.push(1, "following-minute".into(), Value::Null, None);
        assert_eq!(
            restored.advance(1, Some(1), &[], &EmptyModel),
            Ok("event_budget")
        );
        assert_eq!(restored.events[0].cursor, MAX_SAME_TICK + 1);
    }

    #[test]
    fn restored_archive_keeps_cursors_and_rejects_a_gap() {
        let mut timeline = Timeline::new(7, &[], &EmptyModel).unwrap();
        for _ in 0..3 {
            timeline
                .record_observation("observation", Value::Null)
                .unwrap();
        }
        let archived = timeline.archive_events();
        assert_eq!(timeline.event_cursor(), 3);
        assert!(timeline.events.is_empty());
        let mut broken = archived.clone();
        broken[1].cursor = 4;
        assert_eq!(
            timeline.restore_archived_events(broken),
            Err("ARCHIVE_MISMATCH")
        );
        timeline.restore_archived_events(archived.clone()).unwrap();
        assert_eq!(timeline.event_cursor(), 3);
        assert_eq!(timeline.events, archived);
        timeline.restore_archived_events(archived).unwrap();
    }

    #[test]
    fn normal_delay_rejects_below_the_three_sigma_floor_before_rounding() {
        let delay = Delay::TruncatedNormal {
            mean_minutes: 10.0,
            standard_deviation_minutes: 1.0,
            min_minutes: 1.0,
        };
        // The first pair is four standard deviations below the mean.
        let mut draws = [(-8.0_f64).exp(), 0.5, 0.5, 0.5].into_iter();
        assert_eq!(delay.sample(|| draws.next().unwrap()), Ok(9));
        assert_eq!(draws.len(), 0);
    }

    #[test]
    fn normal_delay_returns_an_error_when_its_sampling_budget_is_exhausted() {
        let delay = Delay::TruncatedNormal {
            mean_minutes: 10.0,
            standard_deviation_minutes: 1.0,
            min_minutes: 10.0,
        };
        let mut draws = 0;
        let result = delay.sample(|| {
            draws += 1;
            0.5
        });
        assert_eq!(result, Err("DELAY_SAMPLE_LIMIT"));
        assert_eq!(draws, 128);
    }
}
