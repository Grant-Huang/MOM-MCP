use mom_des::{Candidate, Delay, Event, Intervention, Model};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const ID: &str = "cnc_wear";
pub const VERSION: u32 = 1;
pub const LEGACY_ASSET: &str = "CNC-1";

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cnc {
    #[serde(skip_serializing_if = "Option::is_none")]
    asset: Option<String>,
    alarm_mean_minutes: f64,
    alarm_enabled: bool,
    stop_on_alarm: bool,
    repair_mean_minutes: f64,
    wear_per_minute: f64,
    // Missing overrides keep legacy RNG streams and serialized fingerprints unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    alarm_delay: Option<Delay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repair_delay: Option<Delay>,
}

impl Default for Cnc {
    fn default() -> Self {
        Self {
            asset: None,
            alarm_mean_minutes: 24.0,
            alarm_enabled: true,
            stop_on_alarm: false,
            repair_mean_minutes: 5.0,
            wear_per_minute: 0.03,
            alarm_delay: None,
            repair_delay: None,
        }
    }
}

impl Cnc {
    pub fn load(parameters: Value) -> Result<Self, String> {
        let model: Self = serde_json::from_value(parameters).map_err(|err| err.to_string())?;
        if model.asset.as_deref().is_some_and(|asset| {
            asset.is_empty()
                || asset.len() > 64
                || !asset
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }) {
            return Err("invalid CNC asset identifier".into());
        }
        for (name, value) in [
            ("alarm_mean_minutes", model.alarm_mean_minutes),
            ("repair_mean_minutes", model.repair_mean_minutes),
        ] {
            if !(Delay::Exponential {
                mean_minutes: value,
            })
            .valid()
            {
                return Err(format!("{name} must be positive and bounded"));
            }
        }
        for (name, delay) in [
            ("alarm_delay", &model.alarm_delay),
            ("repair_delay", &model.repair_delay),
        ] {
            if delay.as_ref().is_some_and(|delay| !delay.valid()) {
                return Err(format!("{name} must use a valid positive delay"));
            }
        }
        if !model.wear_per_minute.is_finite()
            || !(0.0 < model.wear_per_minute && model.wear_per_minute <= 1.0)
        {
            return Err("wear_per_minute must be in (0, 1]".into());
        }
        Ok(model)
    }

    fn asset(&self) -> &str {
        self.asset.as_deref().unwrap_or(LEGACY_ASSET)
    }

    pub fn modeled_wear(&self, minutes_since_repair: u64) -> f64 {
        minutes_since_repair as f64 * self.wear_per_minute
    }

    fn alarm(&self, cycle_start: u64) -> Candidate {
        Candidate::Delayed {
            kind: "cnc_vibration".into(),
            stream: "vibration".into(),
            delay: self.alarm_delay.clone().unwrap_or(Delay::Exponential {
                mean_minutes: self.alarm_mean_minutes,
            }),
            payload: json!({"cycle_start":cycle_start}),
        }
    }
}

impl Model for Cnc {
    fn initial(&self) -> Vec<Candidate> {
        if self.alarm_enabled {
            vec![self.alarm(0)]
        } else {
            vec![]
        }
    }

    fn on_event(&self, event: &mut Event) -> Vec<Candidate> {
        match event.kind.as_str() {
            "cnc_repair_completed" if self.alarm_enabled => vec![self.alarm(event.minute)],
            "cnc_vibration" => {
                // Mock wear and process capability are derived from time since maintenance.
                let age = event.minute
                    - event.payload["cycle_start"]
                        .as_u64()
                        .expect("CNC cycle start");
                let wear = self.modeled_wear(age);
                let vibration = 1.8 + 2.0 * wear;
                let excess = (wear - 0.4).max(0.0);
                let cpk = ((0.025 - 0.012 * excess) / (0.009 * (1.0 + 0.35 * excess))).max(0.0);
                event.payload = json!({"asset":self.asset(),"severity":"warning","vibration_mm_s":round(vibration)});
                let mut events = vec![Candidate::Immediate {
                    kind: "cnc_quality_check".into(),
                    payload: json!({"asset":self.asset(),"inspection":"required","cpk":round(cpk)}),
                }];
                if self.stop_on_alarm {
                    events.insert(
                        0,
                        Candidate::Immediate {
                            kind: "cnc_equipment_stopped".into(),
                            payload: json!({"asset":self.asset(),"reason":"VIBRATION_LIMIT"}),
                        },
                    );
                }
                events
            }
            _ => vec![],
        }
    }

    fn intervention(&self, action: &str) -> Option<Intervention> {
        (action == "maintenance").then(|| Intervention {
            cancel: vec!["cnc_vibration".into(), "cnc_repair_completed".into()],
            schedule: vec![
                Candidate::Immediate {
                    kind: "cnc_repair_started".into(),
                    payload: json!({"asset":self.asset()}),
                },
                Candidate::Delayed {
                    kind: "cnc_repair_completed".into(),
                    stream: "maintenance".into(),
                    delay: self.repair_delay.clone().unwrap_or(Delay::Exponential {
                        mean_minutes: self.repair_mean_minutes,
                    }),
                    payload: json!({"asset":self.asset()}),
                },
            ],
        })
    }

    fn diagnosis(&self) -> Value {
        if self.alarm_enabled {
            json!({"root_cause":"spindle_wear","asset":self.asset()})
        } else {
            json!({"root_cause":"incoming_material","batch":"LOT-1"})
        }
    }
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}
