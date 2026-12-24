//! Replayable work-order stage boundaries for lean flow analysis.
//!
//! Stages are DES time boundaries only — no KPI aggregation. Bound read-only
//! publication of these kinds waits on a separate R3 会签.

use std::collections::BTreeMap;

use mom_des::Timeline;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const CHANGED: &str = "work_order_stage_changed";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    WaitingMaterial,
    WaitingEquipment,
    Processing,
    WaitingQuality,
    Rework,
    /// On the way to the work center of the next operation.
    Handling,
}

impl Stage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::WaitingMaterial => "waiting_material",
            Self::WaitingEquipment => "waiting_equipment",
            Self::Processing => "processing",
            Self::WaitingQuality => "waiting_quality",
            Self::Rework => "rework",
            Self::Handling => "handling",
        }
    }

    pub(crate) const ALL: [Self; 6] = [
        Self::WaitingMaterial,
        Self::WaitingEquipment,
        Self::Processing,
        Self::WaitingQuality,
        Self::Rework,
        Self::Handling,
    ];

    /// The recorded stage name, or nothing for a name this version does not know.
    pub(crate) fn known(name: &str) -> Option<&'static str> {
        Self::ALL
            .iter()
            .map(|stage| stage.as_str())
            .find(|known| *known == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Observation {
    pub work_order: String,
    pub stage: Option<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_center: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Fact {
    pub work_order: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_stage: Option<Stage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_center: Option<String>,
}

impl Fact {
    pub(crate) fn payload(&self) -> Value {
        let mut payload = json!({
            "work_order": self.work_order,
            "stage": self.stage.map(Stage::as_str),
        });
        if let Some(previous) = self.previous_stage {
            payload["previous_stage"] = json!(previous.as_str());
        }
        if let Some(center) = &self.work_center {
            payload["work_center"] = json!(center);
        }
        payload
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct Monitor {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    current: BTreeMap<String, Stage>,
    /// Work center of each current stage. Absent for runs saved before centers were tracked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    centers: BTreeMap<String, String>,
}

impl Monitor {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn sync(
        &mut self,
        timeline: &mut Timeline,
        observed: BTreeMap<String, Observation>,
    ) -> Result<Vec<Fact>, &'static str> {
        let mut facts = Vec::new();
        let mut next = BTreeMap::new();
        let mut centers = BTreeMap::new();
        for (work_order, observation) in &observed {
            if let Some(stage) = observation.stage {
                next.insert(work_order.clone(), stage);
            }
            if let (Some(_), Some(center)) = (observation.stage, &observation.work_center) {
                centers.insert(work_order.clone(), center.clone());
            }
            let previous = self.current.get(work_order).copied();
            // Machining can hand over straight to assembly: same stage, different center.
            // Without a boundary here the whole assembly time would count as machining.
            let moved = matches!(
                (self.centers.get(work_order), &observation.work_center),
                (Some(before), Some(now)) if before != now
            );
            if previous == observation.stage && !moved {
                continue;
            }
            let fact = Fact {
                work_order: work_order.clone(),
                stage: observation.stage,
                previous_stage: previous,
                work_center: observation.work_center.clone(),
            };
            timeline.record_observation(CHANGED, fact.payload())?;
            facts.push(fact);
        }
        for work_order in self.current.keys() {
            if observed.contains_key(work_order) {
                continue;
            }
            let previous = self.current.get(work_order).copied();
            let fact = Fact {
                work_order: work_order.clone(),
                stage: None,
                previous_stage: previous,
                work_center: None,
            };
            timeline.record_observation(CHANGED, fact.payload())?;
            facts.push(fact);
        }
        self.current = next;
        self.centers = centers;
        Ok(facts)
    }

    pub(crate) fn apply_recorded(&mut self, facts: &[Fact]) {
        for fact in facts {
            match (fact.stage, &fact.work_center) {
                (Some(_), Some(center)) => {
                    self.centers.insert(fact.work_order.clone(), center.clone());
                }
                _ => {
                    self.centers.remove(&fact.work_order);
                }
            }
            match fact.stage {
                Some(stage) => {
                    self.current.insert(fact.work_order.clone(), stage);
                }
                None => {
                    self.current.remove(&fact.work_order);
                }
            }
        }
    }
}

pub(crate) fn is_stage_event(kind: &str) -> bool {
    kind == CHANGED
}

#[cfg(test)]
mod tests {
    use super::*;
    use mom_des::{Candidate, Event, Intervention, Model};

    struct NoModel;
    impl Model for NoModel {
        fn initial(&self) -> Vec<Candidate> {
            Vec::new()
        }
        fn on_event(&self, _: &mut Event) -> Vec<Candidate> {
            Vec::new()
        }
        fn intervention(&self, _: &str) -> Option<Intervention> {
            None
        }
        fn diagnosis(&self) -> Value {
            Value::Null
        }
    }

    fn at(stage: Stage, center: &str) -> BTreeMap<String, Observation> {
        BTreeMap::from([(
            "WO-1".to_owned(),
            Observation {
                work_order: "WO-1".into(),
                stage: Some(stage),
                work_center: Some(center.into()),
            },
        )])
    }

    #[test]
    fn a_direct_handover_between_centers_is_a_boundary() {
        let mut timeline = Timeline::new(1, &[], &NoModel).unwrap();
        let mut monitor = Monitor::new();
        let count = |monitor: &mut Monitor, timeline: &mut Timeline, center| {
            monitor
                .sync(timeline, at(Stage::Processing, center))
                .unwrap()
                .len()
        };
        assert_eq!(count(&mut monitor, &mut timeline, "WA-VMC"), 1);
        assert_eq!(count(&mut monitor, &mut timeline, "WA-VMC"), 0);
        assert_eq!(count(&mut monitor, &mut timeline, "WA-ASM"), 1);
        let last = timeline.events.last().unwrap();
        assert_eq!(last.payload["work_center"], "WA-ASM");
        assert_eq!(last.payload["previous_stage"], "processing");

        // A run saved before centers were kept must not invent a boundary on resume.
        let mut resumed: Monitor =
            serde_json::from_value(json!({"current":{"WO-1":"processing"}})).unwrap();
        assert_eq!(count(&mut resumed, &mut timeline, "WA-ASM"), 0);
        assert_eq!(count(&mut resumed, &mut timeline, "WA-VMC"), 1);
    }
}
