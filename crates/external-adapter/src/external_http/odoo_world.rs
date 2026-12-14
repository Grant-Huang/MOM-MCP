use std::collections::HashSet;

use serde_json::{Value, json};

use super::{ReadError, odoo_request, read_json, source_client, source_origin};
use reqwest::{Client, StatusCode, Url, header::HeaderValue};

const WORK_ORDERS_PATH: &str = "/json/2/mrp.production/search_read";
const WORK_ORDER_FIELDS: &[&str] = &["name", "state", "product_id", "company_id"];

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
}

fn required_label(value: &Value) -> Result<&str, ReadError> {
    value
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ReadError::InvalidResponse)
}
