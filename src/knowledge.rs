//! Business knowledge a person confirmed for this deployment: metric definitions, name mappings,
//! rules and handling experience. Published as one read-only query. It holds text, never business data.
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const OPERATION: &str = "mes.knowledge.read_confirmed";
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Keep in step with `MAX_ITEMS` in scripts/confirmed_knowledge.py.
const MAX_ITEMS: usize = 200;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Metric,
    Mapping,
    Rule,
    Experience,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    kind: Kind,
    title: String,
    content: String,
    /// Where it applies, in the words of the person who confirmed it.
    scope: String,
    confirmed_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Knowledge {
    updated_at: String,
    items: Vec<Item>,
}

pub fn load(path: &Path) -> anyhow::Result<Knowledge> {
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= MAX_FILE_BYTES,
        "The knowledge file is too large"
    );
    let file: Knowledge = serde_json::from_slice(&std::fs::read(path)?)?;
    anyhow::ensure!(
        file.items.len() <= MAX_ITEMS,
        "The knowledge file has too many items"
    );
    chrono::DateTime::parse_from_rfc3339(&file.updated_at)?;
    Ok(file)
}

/// Adds the operation to a card.
pub fn declare(card: &mut Value) {
    let field = |name: &str, kind: &str, meaning: &str| json!({"name":name,"type":kind,"nullable":false,"meaning":meaning});
    let operation = json!({
        "id": OPERATION, "kind": "query", "capability": "knowledge", "label": "读取已确认的业务知识",
        "status": "enabled", "maturity": "prototype", "freshness": {"mode":"snapshot"},
        "produces": "confirmed_knowledge@1", "parameters": [],
        "fields": [
            field("items", "array", "由人确认过的业务知识，不是现场数据"),
            field("items.id", "string", "知识编号"),
            field("items.kind", "string", "metric 指标口径、mapping 名称与状态对应、rule 规则、experience 处置经验"),
            field("items.title", "string", "主题"),
            field("items.content", "string", "内容"),
            field("items.scope", "string", "适用范围，由确认人填写"),
            field("items.confirmed_at", "string", "确认时间"),
        ],
    });
    card["operations"]
        .as_array_mut()
        .expect("operations array")
        .push(operation);
}

/// Whether a `world.query` call asks for this operation.
pub fn requested(arguments: Option<&Map<String, Value>>) -> bool {
    arguments.is_some_and(|call| call.get("operation") == Some(&json!(OPERATION)))
}

/// Read again for every call, so an import counts without a restart.
pub fn answer(path: &Path, call: &Map<String, Value>) -> Value {
    let fail = |code: &str, message: &str| json!({"ok":false,"protocol_version":1,"code":code,"message":message});
    let plain = call
        .keys()
        .all(|key| matches!(key.as_str(), "operation" | "arguments"));
    let empty = call
        .get("arguments")
        .is_none_or(|value| value.as_object().is_some_and(Map::is_empty));
    if !plain || !empty {
        return fail("INVALID_ARGUMENT", "This operation takes no arguments");
    }
    match load(path) {
        Ok(file) => json!({"ok":true,"protocol_version":1,"operation":OPERATION,"truncated":false,
            "as_of":file.updated_at,"data":{"items":file.items}}),
        Err(_) => fail(
            "WORLD_UNAVAILABLE",
            "The confirmed knowledge cannot be read",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(content: &Value) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), content.to_string()).unwrap();
        file
    }

    fn call(arguments: Value) -> Map<String, Value> {
        json!({"operation":OPERATION,"arguments":arguments})
            .as_object()
            .unwrap()
            .clone()
    }

    #[test]
    fn returns_the_confirmed_items_and_takes_no_arguments() {
        let item = json!({"id":"k1","kind":"metric","title":"良品率","content":"返工件不算良品",
            "scope":"全厂","confirmed_at":"2026-12-25T00:00:00+00:00"});
        let stored = file(&json!({"updated_at":"2026-12-25T01:00:00+00:00","items":[item]}));
        let answered = answer(stored.path(), &call(json!({})));
        assert_eq!(answered["data"]["items"], json!([item]));
        assert_eq!(answered["as_of"], "2026-12-25T01:00:00+00:00");
        assert!(requested(Some(&call(json!({})))));
        let refused = answer(stored.path(), &call(json!({"kind":"metric"})));
        assert_eq!(refused["code"], "INVALID_ARGUMENT");
    }

    #[test]
    fn a_file_with_unknown_content_is_refused() {
        let item = json!({"id":"k1","kind":"metric","title":"t","content":"c","scope":"s",
            "confirmed_at":"2026-12-25T00:00:00+00:00","quote":"原话"});
        for content in [
            json!({"updated_at":"2026-12-25T01:00:00+00:00","items":[item]}),
            json!({"updated_at":"yesterday","items":[]}),
            json!([]),
        ] {
            let stored = file(&content);
            assert!(load(stored.path()).is_err(), "{content}");
            let answered = answer(stored.path(), &call(json!({})));
            assert_eq!(answered["code"], "WORLD_UNAVAILABLE");
        }
    }
}
