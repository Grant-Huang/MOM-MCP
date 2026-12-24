//! Finished products an automatic CNC scenario makes, and the families they belong to.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProductMix {
    /// Finished item number to product.
    products: BTreeMap<String, Product>,
    /// Item numbers picked by the committed cursor in the arrival reference, so replay picks
    /// the same product. Repeating one raises its share.
    sequence: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Product {
    /// Products that share a route and can be read as one value stream.
    pub(crate) family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) machining_duration_minutes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) assembly_duration_minutes: Option<u64>,
}

impl ProductMix {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        use crate::scenario::identifier;
        let used: BTreeSet<_> = self.sequence.iter().collect();
        anyhow::ensure!(
            (1..=8).contains(&self.products.len())
                && (1..=32).contains(&self.sequence.len())
                && used.into_iter().eq(self.products.keys()),
            "product_mix needs 1 to 8 products, each used in a sequence of at most 32"
        );
        for (item, product) in &self.products {
            anyhow::ensure!(
                identifier(item)
                    && identifier(&product.family)
                    && [
                        product.machining_duration_minutes,
                        product.assembly_duration_minutes
                    ]
                    .into_iter()
                    .flatten()
                    .all(|minutes| (1..=mom_des::MAX_STEP_MINUTES).contains(&minutes)),
                "invalid product_mix entry: {item}"
            );
        }
        Ok(())
    }

    pub(crate) fn contains(&self, item: &str) -> bool {
        self.products.contains_key(item)
    }

    /// Item number and product of an arrived order. Orders registered by hand have none.
    pub(crate) fn of(&self, order: &str) -> Option<(&str, &Product)> {
        let arrival = crate::mes::arrival_sequence(order)?;
        let item =
            &self.sequence[(arrival.saturating_sub(1) % self.sequence.len() as u64) as usize];
        Some((item, &self.products[item]))
    }

    pub(crate) fn families(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut families = BTreeMap::<&str, Vec<&str>>::new();
        for (item, product) in &self.products {
            families.entry(&product.family).or_default().push(item);
        }
        families
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mix(value: serde_json::Value) -> ProductMix {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn arrivals_take_products_in_turn_and_manual_orders_have_none() {
        let mix = mix(
            json!({"products":{"P-A":{"family":"SHAFT"},"P-B":{"family":"HOUSING"}},
            "sequence":["P-A","P-A","P-B"]}),
        );
        mix.validate().unwrap();
        let items: Vec<_> = (1..=4)
            .map(|n| mix.of(&format!("ARRIVAL-{n}")).unwrap().0.to_owned())
            .collect();
        assert_eq!(items, ["P-A", "P-A", "P-B", "P-A"]);
        assert!(mix.of("WO-1").is_none());
        assert_eq!(mix.families()["HOUSING"], ["P-B"]);
    }

    #[test]
    fn unused_unknown_and_empty_products_are_refused() {
        for value in [
            json!({"products":{"P-A":{"family":"F"}},"sequence":[]}),
            json!({"products":{"P-A":{"family":"F"},"P-B":{"family":"F"}},"sequence":["P-A"]}),
            json!({"products":{"P-A":{"family":"F"}},"sequence":["P-A","P-X"]}),
            json!({"products":{"P-A":{"family":""}},"sequence":["P-A"]}),
            json!({"products":{"P-A":{"family":"F","assembly_duration_minutes":0}},"sequence":["P-A"]}),
        ] {
            assert!(mix(value.clone()).validate().is_err(), "{value}");
        }
    }
}
