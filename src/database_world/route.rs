//! The MES view owns approval, current site applicability and completeness.
use super::{Arguments, Map, ReadError, Refusal, Source, Value, field, json};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const ID: &str = "mes.production.read_approved_route";

pub(super) fn card() -> Value {
    let parameters = ["route_id", "revision"]
        .map(|name| json!({"name": name, "type": "string", "required": true, "max_length": 256}));
    json!({"id": ID, "label": "读取已批准工艺路线", "kind": "query",
    "capability": "production", "produces": "approved_process_route@1",
    "freshness": {"mode": "live"}, "parameters": parameters,
    "fields": [
        field("route_id", "string", "路线编号"), field("revision", "string", "版本"),
        field("status", "string", "审批状态"), field("effective", "boolean", "当前生效"),
        field("complete", "boolean", "路线完整"), field("start", "string", "入口工序"),
        field("nodes", "array", "工序"), field("edges", "array", "有向条件")
    ]})
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Route {
    route_id: String,
    revision: String,
    status: String,
    effective: bool,
    complete: bool,
    #[serde(skip_serializing)]
    truncated: bool,
    start: String,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Node {
    id: String,
    title: String,
}

#[derive(Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(deny_unknown_fields)]
struct Edge {
    from: String,
    to: String,
    label: String,
    kind: String,
}

fn valid(text: &str) -> bool {
    !text.is_empty() && text.trim() == text && !text.chars().any(char::is_control)
}

impl Route {
    fn connected(&self) -> bool {
        let mut next = BTreeMap::new();
        for node in &self.nodes {
            if !valid(&node.id)
                || !valid(&node.title)
                || next.insert(&node.id, Vec::new()).is_some()
            {
                return false;
            }
        }
        if !next.contains_key(&self.start) || self.edges.is_empty() {
            return false;
        }
        let mut unique = BTreeSet::new();
        for edge in &self.edges {
            if !valid(&edge.label)
                || !matches!(edge.kind.as_str(), "main" | "feedback" | "optional")
                || edge.from == edge.to
                || !unique.insert(edge)
                || !next.contains_key(&edge.to)
            {
                return false;
            }
            let Some(targets) = next.get_mut(&edge.from) else {
                return false;
            };
            targets.push(&edge.to);
        }
        let mut seen = BTreeSet::new();
        let mut pending = vec![&self.start];
        while let Some(id) = pending.pop() {
            if seen.insert(id) {
                pending.extend(next[id].iter().copied());
            }
        }
        seen.len() == self.nodes.len()
    }
}

pub(super) fn query(source: &Source, arguments: &Map<String, Value>) -> Result<Value, Refusal> {
    let mut args = Arguments(arguments.clone());
    let mut required = |name| {
        args.text(name)?
            .filter(|s| valid(s))
            .ok_or(Refusal::Invalid("Expected route_id and revision"))
    };
    let id = required("route_id")?;
    let revision = required("revision")?;
    args.done()?;
    let document = source
        .read()?
        .process_route(&id, &revision)?
        .ok_or(Refusal::RouteUnavailable)?;
    let route: Route = serde_json::from_str(&document).map_err(|_| ReadError::InvalidData)?;
    if route.route_id != id
        || route.revision != revision
        || route.truncated
        || !route.complete
        || !route.effective
        || route.status != "approved"
        || !route.connected()
    {
        return Err(Refusal::RouteUnavailable);
    }
    Ok(json!(route))
}
