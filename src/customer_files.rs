//! Tables a customer exported by hand, published next to the bound source and never mixed into it.
//! `scripts/customer_files.py` cleans and links them; this module only serves the result. The file
//! is read once at start, so the card and the rows cannot drift apart.
use std::{collections::BTreeSet, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

// Keep these three in step with scripts/customer_files.py.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FILES: usize = 10;
/// What an evidence pack reads to the end: 50 pages of 100 rows.
const MAX_ROWS: usize = 5000;
const PREFIX: &str = "mes.customer_file.";
const MAX_PAGE_ROWS: u64 = 100;
const DEFAULT_PAGE_ROWS: u64 = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    files: Vec<File>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    id: String,
    label: String,
    /// When the customer exported the table, as stated by the person who imported it.
    exported_at: String,
    fields: Vec<Field>,
    rows: Vec<Map<String, Value>>,
    cleaning: Vec<Cleaning>,
    /// Object numbers that match nothing in the bound source.
    unmapped: Vec<Unmapped>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Type {
    String,
    Number,
    Datetime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    name: String,
    #[serde(rename = "type")]
    kind: Type,
    unit: Option<String>,
    meaning: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cleaning {
    rule: String,
    path: String,
    removed: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Unmapped {
    field: String,
    values: Vec<String>,
}

pub fn load(path: &Path) -> anyhow::Result<Vec<File>> {
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= MAX_BYTES,
        "The customer files are too large"
    );
    let Document { files } = serde_json::from_slice(&std::fs::read(path)?)?;
    anyhow::ensure!(files.len() <= MAX_FILES, "Too many customer files");
    let mut ids = BTreeSet::new();
    for file in &files {
        let valid = (1..=40).contains(&file.id.len())
            && file
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            && ids.insert(&file.id);
        anyhow::ensure!(valid, "Invalid or repeated customer file ID");
        anyhow::ensure!(
            file.rows.len() <= MAX_ROWS,
            "A customer file has too many rows"
        );
        chrono::DateTime::parse_from_rfc3339(&file.exported_at)?;
        let names: BTreeSet<_> = file.fields.iter().map(|field| &field.name).collect();
        anyhow::ensure!(
            names.len() == file.fields.len()
                && file
                    .rows
                    .iter()
                    .all(|row| row.keys().all(|key| names.contains(key))),
            "A customer file has undeclared columns"
        );
    }
    Ok(files)
}

impl File {
    pub fn operation(&self) -> String {
        format!("{PREFIX}{}", self.id)
    }

    fn has_times(&self) -> bool {
        self.fields
            .iter()
            .any(|field| matches!(field.kind, Type::Datetime))
    }

    fn describe(&self) -> Value {
        let mut fields = vec![
            json!({"name":"items","type":"array","nullable":false,"meaning":"客户文件里的记录，不是业务系统的实时数据"}),
            json!({"name":"next_offset","type":"integer","nullable":true,"null_means":"已到末页","meaning":"续页位置"}),
        ];
        for field in &self.fields {
            let kind = match field.kind {
                Type::Number => "number",
                Type::String | Type::Datetime => "string",
            };
            let mut entry = json!({"name":format!("items.{}", field.name),"type":kind,"nullable":true,
                "null_means":"客户文件里没有填写","meaning":field.meaning});
            if let Some(unit) = &field.unit {
                entry["unit"] = json!(unit);
            }
            fields.push(entry);
        }
        json!({
            "id": self.operation(), "kind": "query", "capability": "customer_file",
            "label": format!("客户文件：{}（导出于 {}）", self.label, self.exported_at),
            "status": "enabled", "maturity": "prototype", "freshness": {"mode":"snapshot"},
            "parameters": [
                {"name":"limit","type":"integer","required":false,"min_value":1,"max_value":MAX_PAGE_ROWS},
                {"name":"offset","type":"integer","required":false,"min_value":0,"max_value":MAX_ROWS},
            ],
            "fields": fields,
        })
    }

    fn page(&self, arguments: &Map<String, Value>) -> Option<Value> {
        let number = |name: &str, default: u64| match arguments.get(name) {
            None => Some(default),
            Some(value) => value.as_u64(),
        };
        let limit =
            number("limit", DEFAULT_PAGE_ROWS).filter(|n| (1..=MAX_PAGE_ROWS).contains(n))?;
        let offset = number("offset", 0)? as usize;
        let known = |name: &String| matches!(name.as_str(), "limit" | "offset");
        if !arguments.keys().all(known) {
            return None;
        }
        let end = self.rows.len().min(offset.saturating_add(limit as usize));
        let mut answer = json!({"ok":true,"protocol_version":1,"operation":self.operation(),
            "truncated":false,"as_of":self.exported_at,
            "data":{"items":self.rows.get(offset..end).unwrap_or_default(),
                "next_offset":(end < self.rows.len()).then_some(end),"total":self.rows.len(),
                "source_kind":"customer_file","label":self.label,"exported_at":self.exported_at,
                "cleaning":self.cleaning,"unmapped":self.unmapped}});
        if self.has_times() {
            // Every time carries its own offset, unlike the run's virtual minutes.
            answer["time_base"] = json!("rfc3339");
        }
        Some(answer)
    }
}

/// Adds one operation per file to a card.
pub fn declare(files: &[File], card: &mut Value) {
    card["operations"]
        .as_array_mut()
        .expect("operations array")
        .extend(files.iter().map(File::describe));
}

/// Answers a `world.query` call for one of the files, or `None` if it asks for something else.
pub fn answer(files: &[File], call: &Map<String, Value>) -> Option<Value> {
    let id = call.get("operation")?.as_str()?.strip_prefix(PREFIX)?;
    let file = files.iter().find(|file| file.id == id)?;
    let plain = call
        .keys()
        .all(|key| matches!(key.as_str(), "operation" | "arguments"));
    let page = match call.get("arguments") {
        None => file.page(&Map::new()),
        Some(value) => value.as_object().and_then(|arguments| file.page(arguments)),
    };
    Some(page.filter(|_| plain).unwrap_or_else(|| {
        json!({"ok":false,"protocol_version":1,"code":"INVALID_ARGUMENT","message":"Invalid arguments"})
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(rows: Value) -> Value {
        json!({"files":[{"id":"stops","label":"停机记录","exported_at":"2026-12-25T08:00:00+08:00",
            "fields":[{"name":"equipment_id","type":"string","unit":null,"meaning":"设备编号"},
                {"name":"minutes","type":"number","unit":"分钟","meaning":"停机时长"}],
            "rows":rows,"cleaning":[{"rule":"drop_total_rows","path":"items","removed":1}],
            "unmapped":[{"field":"items.equipment_id","values":["M-9"]}]}]})
    }

    fn read(content: &Value) -> anyhow::Result<Vec<File>> {
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), content.to_string())?;
        load(file.path())
    }

    fn call(arguments: Value) -> Map<String, Value> {
        let call = json!({"operation":"mes.customer_file.stops","arguments":arguments});
        call.as_object().unwrap().clone()
    }

    #[test]
    fn pages_to_the_end_and_names_the_export() {
        let rows: Vec<_> = (0..120)
            .map(|n| json!({"equipment_id":"M-1","minutes":n}))
            .collect();
        let files = read(&document(json!(rows))).unwrap();
        let first = answer(&files, &call(json!({"limit":100}))).unwrap();
        assert_eq!(first["as_of"], "2026-12-25T08:00:00+08:00");
        assert_eq!(first["data"]["next_offset"], 100);
        let last = answer(&files, &call(json!({"limit":100,"offset":100}))).unwrap();
        assert_eq!(last["data"]["items"].as_array().unwrap().len(), 20);
        assert!(last["data"]["next_offset"].is_null());
        for wrong in [
            json!({"limit":0}),
            json!({"limit":101}),
            json!({"offset":-1}),
            json!({"x":1}),
            json!([]),
        ] {
            assert_eq!(
                answer(&files, &call(wrong)).unwrap()["code"],
                "INVALID_ARGUMENT"
            );
        }
        let mut card = json!({"operations":[]});
        declare(&files, &mut card);
        assert_eq!(
            card["operations"][0]["label"],
            "客户文件：停机记录（导出于 2026-12-25T08:00:00+08:00）"
        );
        let other = json!({"operation":"mes.equipment.list"});
        assert!(answer(&files, other.as_object().unwrap()).is_none());
    }

    #[test]
    fn a_file_that_does_not_match_its_declaration_is_refused() {
        assert!(read(&document(json!([{"secret":"x"}]))).is_err());
        assert!(read(&document(json!(vec![json!({}); MAX_ROWS + 1]))).is_err());
        for (pointer, value) in [
            ("/files/0/id", "../x"),
            ("/files/0/exported_at", "2026-12-25"),
        ] {
            let mut wrong = document(json!([]));
            *wrong.pointer_mut(pointer).unwrap() = json!(value);
            assert!(read(&wrong).is_err(), "{pointer}");
        }
    }
}
