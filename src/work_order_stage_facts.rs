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
}

impl Stage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::WaitingMaterial => "waiting_material",
            Self::WaitingEquipment => "waiting_equipment",
            Self::Processing => "processing",
            Self::WaitingQuality => "waiting_quality",
            Self::Rework => "rework",
        }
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
        for (work_order, observation) in &observed {
            if let Some(stage) = observation.stage {
                next.insert(work_order.clone(), stage);
            }
            let previous = self.current.get(work_order).copied();
            if previous == observation.stage {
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
        Ok(facts)
    }

    pub(crate) fn apply_recorded(&mut self, facts: &[Fact]) {
        for fact in facts {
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
