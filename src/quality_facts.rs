mod phenomena;
pub(crate) mod sampling;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const INSPECTION: &str = "quality_inspection_completed";
pub(crate) const REWORK_STARTED: &str = "quality_rework_started";
pub(crate) const REWORK_COMPLETED: &str = "quality_rework_completed";
pub(crate) const SCRAPPED: &str = "quality_output_scrapped";
pub(crate) const FIRST_ARTICLE_FAILED: &str = "first_article_inspection_failed";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling_v1: Option<sampling::Plan>,
    pub rework_minutes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrap_every: Option<std::num::NonZeroU64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_characteristics: Vec<String>,
    /// Needs `sampling_v1`, whose failed characteristics the rules refer to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect_phenomena: Option<phenomena::Catalog>,
}

impl Config {
    pub(crate) fn valid(&self, inspection_minutes: u64) -> bool {
        self.sampling_v1.as_ref().is_none_or(sampling::Plan::valid)
            && self
                .defect_phenomena
                .as_ref()
                .is_none_or(|catalog| self.sampling_v1.is_some() && catalog.valid())
            && self.rework_minutes > 0
            && self.rework_minutes.saturating_add(inspection_minutes) <= mom_des::MAX_STEP_MINUTES
            && self.failed_characteristics.len() <= 32
            && self
                .failed_characteristics
                .iter()
                .all(|id| crate::scenario::identifier(id))
            && self
                .failed_characteristics
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.failed_characteristics.len()
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PendingRework {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_number: Option<u64>,
    pub first_inspection_id: String,
    pub scrap: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Fact {
    pub kind: Kind,
    pub payload: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Inspection,
    ReworkStarted,
    ReworkCompleted,
    Scrapped,
    FirstArticleFailed,
}

impl Kind {
    pub(crate) fn event(&self) -> &'static str {
        match self {
            Self::Inspection => INSPECTION,
            Self::ReworkStarted => REWORK_STARTED,
            Self::ReworkCompleted => REWORK_COMPLETED,
            Self::Scrapped => SCRAPPED,
            Self::FirstArticleFailed => FIRST_ARTICLE_FAILED,
        }
    }
}

pub(crate) fn internal_event(kind: &str) -> bool {
    matches!(
        kind,
        INSPECTION | REWORK_STARTED | REWORK_COMPLETED | SCRAPPED
    )
}

pub(crate) fn bound_first_article(payload: &Value) -> Value {
    json!({
        "work_order":payload["work_order"],"operation":payload["operation"],
        "equipment_id":payload["equipment_id"],"wip_batch_id":payload["wip_batch_id"],
        "inspection_id":payload["inspection_id"],"failed_characteristics":payload["failed_characteristics"],
    })
}
