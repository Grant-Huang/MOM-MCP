//! Registered defect phenomena, such as a scratch. They say what a defect looks like and stay
//! apart from the characteristics that decide the inspection result.
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::sampling::FEATURES;

/// A versioned dictionary and the rules by which this scenario observes its codes.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalog {
    version: String,
    /// Code to display name.
    codes: BTreeMap<String, String>,
    observed: Vec<Rule>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum Rule {
    /// Seen whenever this characteristic fails its first inspection.
    Failure {
        code: String,
        characteristic: String,
    },
    /// Seen on every `every`-th first inspection from `first`, whatever its result.
    Recurring {
        code: String,
        first: u64,
        every: NonZeroU64,
    },
}

impl Rule {
    fn code(&self) -> &str {
        match self {
            Self::Failure { code, .. } | Self::Recurring { code, .. } => code,
        }
    }

    fn applies(&self, number: u64, failures: &[&str]) -> bool {
        match self {
            Self::Failure { characteristic, .. } => failures.contains(&characteristic.as_str()),
            Self::Recurring { first, every, .. } => {
                number >= *first && (number - first).is_multiple_of(every.get())
            }
        }
    }
}

impl Catalog {
    pub(crate) fn valid(&self) -> bool {
        crate::scenario::identifier(&self.version)
            && (1..=64).contains(&self.codes.len())
            && self.codes.iter().all(|(code, name)| {
                crate::scenario::identifier(code)
                    && !name.trim().is_empty()
                    && name.chars().count() <= 64
            })
            && self.observed.len() <= 64
            && self.observed.iter().all(|rule| {
                self.codes.contains_key(rule.code())
                    && match rule {
                        Rule::Failure { characteristic, .. } => {
                            FEATURES.contains(&characteristic.as_str())
                        }
                        Rule::Recurring { first, .. } => *first > 0,
                    }
            })
    }

    /// What a first inspection records. An empty list means it looked and found none.
    /// Names travel with the record, so it keeps the dictionary version it was made with.
    pub(crate) fn observe(&self, number: u64, failures: &[&str]) -> Value {
        let codes: BTreeSet<_> = self
            .observed
            .iter()
            .filter(|rule| rule.applies(number, failures))
            .map(Rule::code)
            .collect();
        let items: Vec<_> = codes
            .into_iter()
            .map(|code| json!({"code":code,"name":self.codes[code]}))
            .collect();
        json!({"catalog_version":self.version,"items":items})
    }
}

#[test]
fn phenomena_follow_failures_or_recur_on_their_own() {
    let source = json!({
        "version":"SIM-1","codes":{"BURR":"毛刺","SCRATCH":"划伤"},
        "observed":[{"code":"BURR","characteristic":"width"},
            {"code":"SCRATCH","first":3,"every":4}]
    });
    let catalog: Catalog = serde_json::from_value(source.clone()).unwrap();
    assert!(catalog.valid());
    let codes = |number, failures: &[&str]| {
        catalog.observe(number, failures)["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["code"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(codes(1, &["diameter"]).is_empty());
    assert_eq!(codes(2, &["width"]), ["BURR"]);
    // A scratch does not need a failed dimension.
    assert_eq!(codes(3, &[]), ["SCRATCH"]);
    assert_eq!(codes(7, &["width"]), ["BURR", "SCRATCH"]);
    for (path, value) in [
        ("/observed/0/characteristic", json!("colour")),
        ("/observed/0/code", json!("UNKNOWN")),
        ("/observed/1/first", json!(0)),
        ("/codes/BURR", json!(" ")),
        ("/version", json!("")),
    ] {
        let mut bad = source.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let bad: Catalog = serde_json::from_value(bad).unwrap();
        assert!(!bad.valid(), "{path}");
    }
}
