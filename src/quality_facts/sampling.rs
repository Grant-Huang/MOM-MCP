//! Frozen, lot-based final inspection protocol. All dimensions are integer µm.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub seed: u32,
    pub disturbed_start: bool,
    pub calibrated: bool,
    pub missing_trial: bool,
    /// Assignable causes that keep returning after the reference samples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recurring_causes: Vec<Cause>,
}

/// One characteristic drifts on every `every`-th first inspection from `first`.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cause {
    pub characteristic: String,
    pub first: u64,
    pub every: std::num::NonZeroU64,
    pub shift_um: i8,
}

impl Cause {
    fn applies(&self, number: u64) -> bool {
        number >= self.first && (number - self.first).is_multiple_of(self.every.get())
    }
}

pub(super) const FEATURES: [&str; 5] = ["diameter", "width", "height", "depth", "length"];

pub(crate) struct Sample {
    pub evidence: Value,
    pub failures: Vec<&'static str>,
}

// Counter-based noise: retries and the study never consume the DES random stream.
fn draw(seed: u32, index: u64) -> u64 {
    let mut x = index
        .wrapping_add(u64::from(seed) << 32)
        .wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

impl Plan {
    pub fn valid(&self) -> bool {
        self.recurring_causes.len() <= 16
            && self.recurring_causes.iter().all(|cause| {
                cause.first > 0
                    && cause.shift_um != 0
                    && FEATURES.contains(&cause.characteristic.as_str())
            })
    }

    #[cfg(test)]
    pub fn measure(&self, n: u64, recheck: Option<bool>) -> Sample {
        self.measure_with_shift(n, recheck, 0)
    }

    pub fn measure_with_shift(&self, n: u64, recheck: Option<bool>, diameter_shift: u8) -> Sample {
        let number = n;
        let n = if self.disturbed_start { n + 69 } else { n };
        let upper = if n <= 80 { 10020 } else { 10018 };
        let mut failures = Vec::new();
        let mut values = json!({});
        for (i, name) in FEATURES.iter().enumerate() {
            let key = n * 32 + i as u64 * 4 + 2 * u64::from(recheck.is_some());
            let process_noise = (draw(self.seed, key) % 7) as i64 - 3;
            let gauge_error = (draw(self.seed, key + 1) % 3) as i64 - 1;
            let shift = match (recheck, n, i) {
                (Some(true), _, 0) => 30,
                (Some(_), _, _) => 0,
                (None, 51..=60, 0) => 10,
                (None, 61..=70, 0) => process_noise * 3,
                (None, 71, 0 | 1) | (None, 73, 2) | (None, 85, 0) => 30,
                _ => 0,
            };
            let process_effect = if i == 0 && recheck.is_none() {
                i64::from(diameter_shift)
            } else {
                0
            };
            // A recheck measures the reworked part, so the recurring cause is gone.
            let recurring: i64 = self
                .recurring_causes
                .iter()
                .filter(|c| recheck.is_none() && c.characteristic == *name && c.applies(number))
                .map(|c| i64::from(c.shift_um))
                .sum();
            let observed = 10000 + process_noise + shift + gauge_error + process_effect + recurring;
            values[*name] = json!(observed);
            if !(9980..=upper).contains(&observed) {
                failures.push(*name);
            }
        }
        Sample {
            failures,
            evidence: json!({"sample_id":format!("LOT-{n}"),"subgroup":(n-1)/5+1,
            "baseline":n<=50 && recheck.is_none(),"spec_revision":if n<=80 {1}else{2},
            "unit":"um","resolution":1,"lower":9980,"upper":upper,"values":values,
            "opportunities":if recheck.is_none(){5}else{0}}),
        }
    }

    pub fn study(&self) -> Value {
        let mut rows = Vec::new();
        for i in 0..60u64 {
            if self.missing_trial && i == 59 {
                continue;
            }
            let part = i / 6;
            let operator = i / 2 % 3;
            let error = (draw(self.seed, 1_000_000 + i) % 5) as i64 - 2;
            rows.push(json!({"part":part+1,"appraiser":operator+1,"trial":i%2+1,
                "value":9980+4*part as i64+operator as i64+error}));
        }
        for i in (1..rows.len()).rev() {
            let j = draw(self.seed, 2_000_000 + i as u64) % (i as u64 + 1);
            rows.swap(i, j as usize);
        }
        json!({"characteristic":"diameter","unit":"um","resolution":1,"records":rows,
            "calibrated":self.calibrated,"eligible":self.calibrated && !self.missing_trial,
            "missing_trial":self.missing_trial})
    }
}

#[test]
fn fixed_reference() {
    let mut plan = Plan {
        seed: 42,
        disturbed_start: false,
        calibrated: true,
        missing_trial: false,
        recurring_causes: Vec::new(),
    };
    let samples: Vec<_> = (1..=100).map(|n| plan.measure(n, None)).collect();
    assert_eq!(samples.iter().filter(|s| !s.failures.is_empty()).count(), 3);
    let defects: usize = samples.iter().map(|s| s.failures.len()).sum();
    let opportunities: u64 = samples
        .iter()
        .map(|s| s.evidence["opportunities"].as_u64().unwrap())
        .sum();
    assert_eq!(
        (
            defects,
            opportunities,
            defects as u64 * 1_000_000 / opportunities
        ),
        (4, 500, 8000)
    );
    assert_eq!(samples[79].evidence["spec_revision"], 1);
    assert_eq!(samples[80].evidence["spec_revision"], 2);
    assert_eq!(samples[0].evidence, plan.measure(1, None).evidence);
    assert_eq!(plan.measure(71, Some(false)).evidence["opportunities"], 0);
    let study = plan.study();
    let rows = study["records"].as_array().unwrap();
    assert_eq!(rows.len(), 60);
    let cells: std::collections::BTreeSet<_> = rows
        .iter()
        .map(|r| {
            (
                r["part"].as_u64(),
                r["appraiser"].as_u64(),
                r["trial"].as_u64(),
            )
        })
        .collect();
    assert_eq!(cells.len(), 60);
    // Independent balanced-study reference: sum of squared paired differences
    // divided by 2*30 gives repeatability variance 1.95 µm².
    let mut pairs = std::collections::BTreeMap::new();
    for row in rows {
        let key = (
            row["part"].as_u64().unwrap(),
            row["appraiser"].as_u64().unwrap(),
        );
        let values = pairs.entry(key).or_insert([0i64; 2]);
        values[row["trial"].as_u64().unwrap() as usize - 1] = row["value"].as_i64().unwrap();
    }
    assert_eq!(pairs.len(), 30);
    assert_eq!(
        pairs.values().map(|[a, b]| (a - b).pow(2)).sum::<i64>(),
        117
    );
    assert_eq!(study, plan.study());
    plan.calibrated = false;
    assert_eq!(plan.study()["eligible"], false);
    plan.calibrated = true;
    plan.missing_trial = true;
    assert_eq!(plan.study()["eligible"], false);
}

#[test]
fn recurring_causes_return_until_rework() {
    let base = Plan {
        seed: 42,
        disturbed_start: false,
        calibrated: true,
        missing_trial: false,
        recurring_causes: Vec::new(),
    };
    let plan = Plan {
        recurring_causes: vec![Cause {
            characteristic: "width".into(),
            first: 101,
            every: std::num::NonZeroU64::new(9).unwrap(),
            shift_um: 30,
        }],
        ..base.clone()
    };
    assert!(plan.valid());
    // The fixed reference samples stay exactly as published.
    for n in 1..=100 {
        assert_eq!(
            plan.measure(n, None).evidence,
            base.measure(n, None).evidence
        );
    }
    let hits: Vec<_> = (101..=200)
        .filter(|&n| plan.measure(n, None).failures.contains(&"width"))
        .collect();
    assert_eq!(hits, (101..=200).step_by(9).collect::<Vec<u64>>());
    // A successful rework removes the cause.
    assert!(plan.measure(101, Some(false)).failures.is_empty());
    for (name, first, shift_um) in [("colour", 1, 30), ("width", 0, 30), ("width", 1, 0)] {
        let mut bad = plan.clone();
        bad.recurring_causes[0].characteristic = name.into();
        bad.recurring_causes[0].first = first;
        bad.recurring_causes[0].shift_um = shift_um;
        assert!(!bad.valid());
    }
}
