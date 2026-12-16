use std::collections::HashSet;

use serde_json::{Value, json};

use super::{ReadError, odoo_request, read_json, source_client, source_origin};
use reqwest::{Client, StatusCode, Url, header::HeaderValue};

const WORK_ORDERS_PATH: &str = "/json/2/mrp.production/search_read";
const WORK_ORDER_FIELDS: &[&str] = &["name", "state", "product_id", "company_id"];
const STOCK_QUANTS_PATH: &str = "/json/2/stock.quant/search_read";
const STOCK_QUANT_FIELDS: &[&str] = &[
    "id",
    "company_id",
    "product_id",
    "location_id",
    "product_uom_id",
    "quantity",
    "reserved_quantity",
];
const STOCK_MOVES_PATH: &str = "/json/2/stock.move/search_read";
const STOCK_MOVE_FIELDS: &[&str] = &[
    "id",
    "company_id",
    "raw_material_production_id",
    "product_id",
    "location_id",
    "product_uom",
    "product_uom_qty",
    "state",
];
const MATERIAL_MOVE_STATES: &[&str] = &[
    "draft",
    "waiting",
    "confirmed",
    "partially_available",
    "assigned",
    "done",
];

/// An Odoo credential and its fixed company scope, selected by the deployment host.
#[derive(Clone)]
pub struct OdooWorldReader {
    client: Client,
    origin: Url,
    database: String,
    token: String,
    company_id: u64,
}

pub struct OdooWorldOrder {
    pub number: String,
    pub status: String,
    pub product_name: Option<String>,
}

/// One `stock.quant` row scoped to the bound company.
pub struct OdooWorldStockPosition {
    pub quant_id: u64,
    pub item: String,
    pub location: String,
    pub unit: String,
    pub on_hand: i64,
    pub reserved: u64,
}

/// One planned raw-material move for a manufacturing order.
pub struct OdooWorldMaterialRequirement {
    pub work_order: String,
    pub move_id: u64,
    pub material: String,
    pub location: String,
    pub unit: String,
    pub required: u64,
}

impl OdooWorldReader {
    pub fn new(
        base_url: &str,
        database: String,
        token: String,
        company_id: u64,
    ) -> Result<Self, ReadError> {
        if database.trim().is_empty() || HeaderValue::from_str(&database).is_err() {
            return Err(ReadError::InvalidSourceField("database"));
        }
        if token.trim().is_empty() || HeaderValue::from_str(&token).is_err() {
            return Err(ReadError::InvalidSourceField("token"));
        }
        if company_id == 0 || company_id > i64::MAX as u64 {
            return Err(ReadError::InvalidSourceField("company_id"));
        }
        Ok(Self {
            client: source_client()?,
            origin: source_origin(base_url)?,
            database,
            token,
            company_id,
        })
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn company_id(&self) -> u64 {
        self.company_id
    }

    /// Exact business-key lookup checks for ambiguity even when the caller requested limit=1.
    pub async fn read_orders(
        &self,
        number: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OdooWorldOrder>, ReadError> {
        if !(1..=1000).contains(&limit)
            || number.is_some_and(|name| name.trim().is_empty() || name.chars().count() > 256)
        {
            return Err(ReadError::InvalidBinding);
        }
        let mut domain = vec![json!(["company_id", "=", self.company_id])];
        let source_limit = if let Some(number) = number {
            domain.push(json!(["name", "=", number]));
            2
        } else {
            limit
        };
        let response = odoo_request(&self.client, &self.origin, &self.database, WORK_ORDERS_PATH)?
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&json!({
                "domain": domain,
                "fields": WORK_ORDER_FIELDS,
                "order": "name asc, id asc",
                "limit": source_limit,
            }))
            .send()
            .await
            .map_err(|_| ReadError::SourceUnavailable)?;
        if response.status() != StatusCode::OK {
            return Err(ReadError::for_http_status(response.status()));
        }
        let payload = read_json(response).await?;
        let rows = payload.as_array().ok_or(ReadError::InvalidResponse)?;
        let allowed_count = if number.is_some() { 1 } else { limit };
        if rows.len() > allowed_count {
            return Err(ReadError::InvalidResponse);
        }

        let mut seen = HashSet::new();
        rows.iter()
            .map(|row| {
                let actual = required_label(&row["name"])?;
                if actual.chars().count() > 256 || !seen.insert(actual) {
                    return Err(ReadError::InvalidResponse);
                }
                if row["company_id"].get(0).and_then(Value::as_u64) != Some(self.company_id)
                    || number.is_some_and(|expected| actual != expected)
                {
                    return Err(ReadError::UnexpectedRecord);
                }
                let product_name = match &row["product_id"] {
                    Value::Null | Value::Bool(false) => None,
                    product => Some(required_label(&product[1])?.to_owned()),
                };
                Ok(OdooWorldOrder {
                    number: actual.to_owned(),
                    status: required_label(&row["state"])?.to_owned(),
                    product_name,
                })
            })
            .collect()
    }

    /// Exact `stock.quant` read inside the process-bound company.
    pub async fn read_stock_position(
        &self,
        quant_id: u64,
    ) -> Result<OdooWorldStockPosition, ReadError> {
        if quant_id == 0 || quant_id > i64::MAX as u64 {
            return Err(ReadError::InvalidBinding);
        }
        let row = self
            .search_one(
                STOCK_QUANTS_PATH,
                vec![
                    json!(["id", "=", quant_id]),
                    json!(["company_id", "=", self.company_id]),
                ],
                STOCK_QUANT_FIELDS,
            )
            .await?;
        if row["id"].as_u64() != Some(quant_id)
            || row["company_id"].get(0).and_then(Value::as_u64) != Some(self.company_id)
        {
            return Err(ReadError::UnexpectedRecord);
        }
        let on_hand = whole_quantity(&row["quantity"])?;
        let reserved = positive_quantity(&row["reserved_quantity"])?;
        Ok(OdooWorldStockPosition {
            quant_id,
            item: many2one_label(&row["product_id"])?.to_owned(),
            location: many2one_label(&row["location_id"])?.to_owned(),
            unit: many2one_label(&row["product_uom_id"])?.to_owned(),
            on_hand,
            reserved,
        })
    }

    /// Planned raw-material demand for one manufacturing-order move.
    pub async fn read_material_requirement(
        &self,
        work_order: &str,
        move_id: u64,
    ) -> Result<OdooWorldMaterialRequirement, ReadError> {
        if work_order.trim().is_empty()
            || work_order.chars().count() > 256
            || move_id == 0
            || move_id > i64::MAX as u64
        {
            return Err(ReadError::InvalidBinding);
        }
        let order = self
            .search_one(
                WORK_ORDERS_PATH,
                vec![
                    json!(["name", "=", work_order]),
                    json!(["company_id", "=", self.company_id]),
                ],
                &["id", "name", "company_id"],
            )
            .await?;
        let order_id = order["id"].as_u64().ok_or(ReadError::InvalidResponse)?;
        if order["name"].as_str() != Some(work_order)
            || order["company_id"].get(0).and_then(Value::as_u64) != Some(self.company_id)
        {
            return Err(ReadError::UnexpectedRecord);
        }
        let stock_move = self
            .search_one(
                STOCK_MOVES_PATH,
                vec![
                    json!(["id", "=", move_id]),
                    json!(["company_id", "=", self.company_id]),
                    json!(["raw_material_production_id", "=", order_id]),
                ],
                STOCK_MOVE_FIELDS,
            )
            .await?;
        if stock_move["id"].as_u64() != Some(move_id)
            || stock_move["company_id"].get(0).and_then(Value::as_u64) != Some(self.company_id)
            || stock_move["raw_material_production_id"]
                .get(0)
                .and_then(Value::as_u64)
                != Some(order_id)
        {
            return Err(ReadError::UnexpectedRecord);
        }
        let state = required_label(&stock_move["state"])?;
        if !MATERIAL_MOVE_STATES.contains(&state) {
            return Err(ReadError::InvalidResponse);
        }
        Ok(OdooWorldMaterialRequirement {
            work_order: work_order.to_owned(),
            move_id,
            material: many2one_label(&stock_move["product_id"])?.to_owned(),
            location: many2one_label(&stock_move["location_id"])?.to_owned(),
            unit: many2one_label(&stock_move["product_uom"])?.to_owned(),
            required: positive_quantity(&stock_move["product_uom_qty"])?,
        })
    }

    async fn search_one(
        &self,
        path: &str,
        domain: Vec<Value>,
        fields: &[&str],
    ) -> Result<Value, ReadError> {
        let response = odoo_request(&self.client, &self.origin, &self.database, path)?
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&json!({
                "domain": domain,
                "fields": fields,
                "limit": 2,
                "context": {"allowed_company_ids": [self.company_id]},
            }))
            .send()
            .await
            .map_err(|_| ReadError::SourceUnavailable)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => return Err(ReadError::NotVisible),
            status => return Err(ReadError::for_http_status(status)),
        }
        let payload = read_json(response).await?;
        match payload.as_array().map(Vec::as_slice) {
            Some([]) => Err(ReadError::NotVisible),
            Some([row]) => Ok(row.clone()),
            _ => Err(ReadError::InvalidResponse),
        }
    }
}

fn required_label(value: &Value) -> Result<&str, ReadError> {
    value
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ReadError::InvalidResponse)
}

fn many2one_label(value: &Value) -> Result<&str, ReadError> {
    match value {
        Value::Null | Value::Bool(false) => Err(ReadError::InvalidResponse),
        other => required_label(&other[1]),
    }
}

fn whole_quantity(value: &Value) -> Result<i64, ReadError> {
    match value {
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                return Ok(value);
            }
            let Some(value) = number.as_f64() else {
                return Err(ReadError::InvalidResponse);
            };
            if value.fract() == 0.0 && (value as i64) as f64 == value {
                Ok(value as i64)
            } else {
                Err(ReadError::InvalidResponse)
            }
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 40 {
                return Err(ReadError::InvalidResponse);
            }
            if let Ok(value) = trimmed.parse::<i64>() {
                return Ok(value);
            }
            let value: f64 = trimmed.parse().map_err(|_| ReadError::InvalidResponse)?;
            if value.fract() == 0.0 && (value as i64) as f64 == value {
                Ok(value as i64)
            } else {
                Err(ReadError::InvalidResponse)
            }
        }
        _ => Err(ReadError::InvalidResponse),
    }
}

fn positive_quantity(value: &Value) -> Result<u64, ReadError> {
    let quantity = whole_quantity(value)?;
    u64::try_from(quantity).map_err(|_| ReadError::InvalidResponse)
}
