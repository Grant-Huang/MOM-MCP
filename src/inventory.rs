use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde_json::{Map, Value, json};

use crate::{
    catalog::{Action, Spec, object, text},
    scenario::{Rejection, identifier, reject},
};

pub(crate) const LOCATIONS: &[&str] = &["RAW-01", "RAW-02"];
pub(crate) const QUANTITY_SCALE: i64 = 1000;
const MAX_RECEIPT_QUANTITY: i64 = 1_000_000_000 * QUANTITY_SCALE;

pub(crate) fn id_schema() -> Value {
    json!({"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_-]+$"})
}

pub(crate) fn quantity_schema() -> Value {
    json!({"type":"string","minLength":1,"maxLength":32,"pattern":"^[0-9]+(\\.[0-9]{1,3})?$"})
}

fn revision_schema() -> Value {
    json!({"type":"integer","minimum":1,"maximum":u32::MAX})
}

pub(crate) fn receipt_schema() -> Value {
    object(
        &[
            "receipt_id",
            "item_id",
            "revision",
            "unit",
            "quantity",
            "requires_inspection",
            "status",
            "lot_id",
            "supplier_lot",
            "location",
            "posted_cursor",
            "availability",
        ],
        json!({"receipt_id":id_schema(),"item_id":id_schema(),"revision":revision_schema(),
            "unit":text(),"quantity":quantity_schema(),"requires_inspection":{"type":"boolean"},
            "status":{"enum":["draft","tracked","posted"]},"lot_id":{"type":["string","null"]},
            "supplier_lot":{"type":["string","null"]},"location":{"type":["string","null"]},
            "posted_cursor":{"type":["integer","null"],"minimum":1},
            "availability":{"enum":[null,"pending_inspection","available","partially_available","rejected","held"]},
            "inspection_quantities":object(&["accepted","pending","rejected"],
                json!({"accepted":quantity_schema(),"pending":quantity_schema(),"rejected":quantity_schema()})),
            "released_inspection_id":id_schema(),"released_cursor":{"type":"integer","minimum":1},"parent_lot_id":id_schema(),"work_order":id_schema(),"serial_numbers":{"type":"array","items":id_schema()}}),
    )
}

pub(crate) fn spec(action: Action) -> Spec {
    let mut fields = json!({});
    let mut required = Vec::new();
    let write = matches!(
        action,
        Action::CreateReceipt
            | Action::AssignReceiptTracking
            | Action::PostReceipt
            | Action::ReleaseReceiptInspection
            | Action::RecordReceiptDisposition
    );
    if write {
        required.extend(["receipt_id", "expected_cursor", "idempotency_key"]);
        fields["receipt_id"] = id_schema();
        fields["expected_cursor"] = json!({"type":"integer","minimum":0,"maximum":i64::MAX});
        fields["idempotency_key"] = text();
    }
    if matches!(
        action,
        Action::GetStockBalance
            | Action::GetMaterialAvailability
            | Action::ListLots
            | Action::ListInventoryMovements
    ) {
        fields["item_id"] = id_schema();
        fields["revision"] = revision_schema();
        fields["location"] = id_schema();
    }
    if matches!(action, Action::ListLots | Action::ListInventoryMovements) {
        fields["after_receipt_id"] = id_schema();
        fields["limit"] = json!({"type":"integer","minimum":1,"maximum":100});
    }
    let (description, mut output) = match action {
        Action::ListStockLocations => (
            "查询库存库位",
            json!({"locations":{"type":"array","items":id_schema()}}),
        ),
        Action::GetMaterialRequirements => {
            required.push("work_order");
            fields["work_order"] = id_schema();
            (
                "按冻结 BOM 展开物料需求",
                json!({
                "work_order":id_schema(),"snapshot_fingerprint":text(),
                "requirements":{"type":"array","items":object(
                    &["item_id","revision","unit","required","available","shortage"],
                    json!({"item_id":id_schema(),"revision":revision_schema(),"unit":text(),
                        "required":quantity_schema(),"available":quantity_schema(),"shortage":quantity_schema(),"reserved":quantity_schema(),"issued":quantity_schema(),"alternate":crate::bom::alternate_schema()}))}}),
            )
        }
        Action::GetStockBalance | Action::GetMaterialAvailability => {
            required.push("item_id");
            if action == Action::GetMaterialAvailability {
                required.push("revision");
            }
            (
                "按物料及可选版本、库位查询库存余额",
                json!({"balance":object(
                &["item_id","revision","location","unit","on_hand","pending_inspection","available"],
                json!({"item_id":id_schema(),"revision":{"type":["integer","null"]},
                    "location":{"type":["string","null"]},"unit":text(),
                    "on_hand":quantity_schema(),"pending_inspection":quantity_schema(),
                    "available":quantity_schema(),"reserved":quantity_schema(),"held_unallocated":quantity_schema()}))}),
            )
        }
        Action::ListLots | Action::ListInventoryMovements => {
            let (description, key) = if action == Action::ListLots {
                ("分页查询已入库批次", "lots")
            } else {
                ("按业务类型分页查询库存流水", "movements")
            };
            let mut output = json!({"next_after_receipt_id":{"type":["string","null"]}});
            output[key] = json!({"type":"array","items":receipt_schema()});
            (description, output)
        }
        Action::GetLot => {
            required.push("lot_id");
            fields["lot_id"] = id_schema();
            ("按批次编号查询入库追踪", json!({"lot":receipt_schema()}))
        }
        Action::CreateReceipt => {
            required.extend(["item_id", "revision", "quantity", "requires_inspection"]);
            fields["item_id"] = id_schema();
            fields["revision"] = revision_schema();
            fields["quantity"] = quantity_schema();
            fields["requires_inspection"] = json!({"type":"boolean"});
            ("创建待过账收货单", json!({"receipt":receipt_schema()}))
        }
        Action::AssignReceiptTracking => {
            required.extend(["lot_id", "supplier_lot", "location"]);
            for field in ["lot_id", "supplier_lot", "location"] {
                fields[field] = id_schema();
            }
            (
                "分配内部批次、供应商批次和库位",
                json!({"receipt":receipt_schema()}),
            )
        }
        Action::ReleaseReceiptInspection => {
            required.push("inspection_id");
            fields["inspection_id"] = id_schema();
            (
                "按合格来料检验放行收货",
                json!({"receipt":receipt_schema()}),
            )
        }
        Action::RecordReceiptDisposition => {
            required.extend(["inspection_id", "decision", "quantity"]);
            fields["inspection_id"] = id_schema();
            fields["decision"] = json!({"type":"string","enum":["accept","reject"]});
            fields["quantity"] = quantity_schema();
            (
                "按来料检验结果放行或拒收指定数量",
                json!({"receipt":receipt_schema()}),
            )
        }
        Action::PostReceipt => ("收货过账并登记库存", json!({"receipt":receipt_schema()})),
        _ => unreachable!("receipt action"),
    };
    if action == Action::ListInventoryMovements {
        fields["movement_type"] = json!({"type":"string","enum":["receipt","issue","return","transfer","receipt_reversal","operation_reversal"]});
        fields["after_movement_id"] = id_schema();
    }
    output["ok"] = json!({"const":true});
    output["run_id"] = text();
    if write {
        output["cursor"] = json!({"type":"integer","minimum":0});
    }
    if action == Action::ListLots {
        fields["include_split_lots"] = json!({"type":"boolean"});
        fields["after_lot_id"] = id_schema();
        output["next_after_lot_id"] = json!({"type":["string","null"]});
    }
    let output_required: Vec<_> = output
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut output_required = output_required;
    if action == Action::ListLots {
        output_required.retain(|field| *field != "next_after_lot_id");
    }
    let mut output_schema = json!({"oneOf":[object(&output_required,output.clone()),
        object(&["ok","code","field"],json!({"ok":{"const":false},"code":text(),"field":text()}))]});
    if action == Action::ListInventoryMovements {
        output_schema["oneOf"].as_array_mut().unwrap().push(object(
            &["ok","run_id","movements","next_after_movement_id"],
            json!({"ok":{"const":true},"run_id":text(),"movements":{"type":"array","items":crate::reservations::row_schema()},
                "next_after_movement_id":{"type":["string","null"]}}),
        ));
        output_schema["oneOf"].as_array_mut().unwrap().push(object(
            &["ok","run_id","movements","next_after_movement_id"],
            json!({"ok":{"const":true},"run_id":text(),"movements":{"type":"array","items":crate::reservations::return_schema()},
                "next_after_movement_id":{"type":["string","null"]}}),
        ));
        output_schema["oneOf"].as_array_mut().unwrap().push(object(
            &["ok","run_id","movements","next_after_movement_id"],
            json!({"ok":{"const":true},"run_id":text(),"movements":{"type":"array","items":crate::transfers::row_schema()},
                "next_after_movement_id":{"type":["string","null"]}}),
        ));
        output_schema["oneOf"].as_array_mut().unwrap().push(object(
            &["ok","run_id","movements","next_after_movement_id"],
            json!({"ok":{"const":true},"run_id":text(),"movements":{"type":"array","items":crate::receipt_reversals::row_schema()},
                "next_after_movement_id":{"type":["string","null"]}}),
        ));
        output_schema["oneOf"].as_array_mut().unwrap().push(object(
            &["ok","run_id","movements","next_after_movement_id"],
            json!({"ok":{"const":true},"run_id":text(),"movements":{"type":"array","items":crate::operation_reversals::row_schema()},
                "next_after_movement_id":{"type":["string","null"]}}),
        ));
        output_schema["anyOf"] = output_schema
            .as_object_mut()
            .unwrap()
            .remove("oneOf")
            .unwrap();
    }
    Spec {
        name: action.name(),
        description,
        domain: "inventory",
        effect: if write { "write" } else { "read" },
        input: object(&required, fields),
        output: output_schema,
        preconditions: &["run_open", "tool_enabled_in_scenario"],
        side_effect: if write { action.name() } else { "none" },
        errors: &[
            "INVALID_ARGUMENT",
            "ITEM_NOT_FOUND",
            "ITEM_REVISION_NOT_FOUND",
            "ITEM_REVISION_NOT_PUBLISHED",
            "RECEIPT_ALREADY_EXISTS",
            "RECEIPT_NOT_FOUND",
            "RECEIPT_ALREADY_POSTED",
            "RECEIPT_TRACKING_REQUIRED",
            "LOCATION_NOT_FOUND",
            "LOT_ALREADY_ASSIGNED",
            "LOT_NOT_FOUND",
            "VERSION_CONFLICT",
            "IDEMPOTENCY_CONFLICT",
            "RECEIPT_INSPECTION_NOT_PENDING",
            "RECEIPT_INSPECTION_NOT_PASSED",
            "RECEIPT_INSPECTION_RESULT_MISMATCH",
            "RECEIPT_INSPECTION_ALREADY_USED",
            "RECEIPT_PENDING_QUANTITY_EXCEEDED",
            "ORDER_SNAPSHOT_NOT_FOUND",
            "BOM_QUANTITY_UNSUPPORTED",
            "BOM_EXPANSION_LIMIT",
        ],
        visibility: "run",
    }
}

pub(crate) fn parse_quantity(value: &str) -> Option<i64> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || (value.contains('.') && fraction.is_empty())
        || fraction.len() > 3
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.parse::<i64>().ok()?.checked_mul(QUANTITY_SCALE)?;
    let fraction_milli =
        fraction.parse::<i64>().unwrap_or(0) * 10_i64.pow((3 - fraction.len()) as u32);
    whole
        .checked_add(fraction_milli)
        .filter(|q| (1..=MAX_RECEIPT_QUANTITY).contains(q))
}

pub(crate) fn quantity(milli: i64) -> String {
    let whole = milli / QUANTITY_SCALE;
    let remainder = milli % QUANTITY_SCALE;
    if remainder == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{remainder:03}")
            .trim_end_matches('0')
            .to_owned()
    }
}

fn record(row: &Row<'_>) -> rusqlite::Result<Value> {
    let inspection = row.get::<_, bool>(5)?;
    let lot = row.get::<_, Option<String>>(6)?;
    let posted = row.get::<_, Option<i64>>(9)?;
    let status = if posted.is_some() {
        "posted"
    } else if lot.is_some() {
        "tracked"
    } else {
        "draft"
    };
    let released: Option<String> = row.get(10)?;
    let amount: i64 = row.get(4)?;
    let availability = posted.map(|_| {
        if inspection && released.is_none() {
            "pending_inspection"
        } else {
            "available"
        }
    });
    let mut response = json!({"receipt_id":row.get::<_,String>(0)?,"item_id":row.get::<_,String>(1)?,
        "revision":row.get::<_,i64>(2)?,"unit":row.get::<_,String>(3)?,"quantity":quantity(amount),
        "requires_inspection":inspection,"lot_id":lot,"supplier_lot":row.get::<_,Option<String>>(7)?,
        "location":row.get::<_,Option<String>>(8)?,"posted_cursor":posted,"status":status,
        "availability":availability});
    if let Some(released) = released {
        response["released_inspection_id"] = json!(released);
        response["released_cursor"] = json!(row.get::<_, i64>(11)?);
    }
    if let Some(order) = row.get::<_, Option<String>>(12)? {
        let serials: String = row.get(13)?;
        response["work_order"] = json!(order);
        response["serial_numbers"] = serde_json::from_str(&serials).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                13,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    }
    if let Some(pending) = row.get::<_, Option<i64>>(14)? {
        let rejected: i64 = row.get(15)?;
        let accepted = amount - pending - rejected;
        response["inspection_quantities"] = json!({"accepted":quantity(accepted),"pending":quantity(pending),"rejected":quantity(rejected)});
        response["availability"] = json!(match (accepted > 0, pending > 0) {
            (true, true) => "partially_available",
            (false, true) => "pending_inspection",
            (false, false) if rejected > 0 => "rejected",
            _ => "available",
        });
    }
    Ok(response)
}

const RECEIPT_COLUMNS: &str = "receipt,item,revision,unit,quantity,requires_inspection,lot,supplier_lot,location,posted_cursor,
    (SELECT inspection FROM stock_receipt_releases r WHERE r.run=stock_receipts.run AND r.receipt=stock_receipts.receipt),
    (SELECT released_cursor FROM stock_receipt_releases r WHERE r.run=stock_receipts.run AND r.receipt=stock_receipts.receipt),
    (SELECT work_order FROM stock_work_order_output o WHERE o.run=stock_receipts.run AND o.receipt=stock_receipts.receipt),
    (SELECT serial_numbers FROM stock_work_order_output o WHERE o.run=stock_receipts.run AND o.receipt=stock_receipts.receipt)";

const DISPOSITION_JOIN: &str = "LEFT JOIN stock_receipt_disposition_summary d
    ON d.disposition_run=stock_receipts.run AND d.disposition_receipt=stock_receipts.receipt";

pub(crate) fn read(tx: &Transaction<'_>, run: &str, id: &str) -> rusqlite::Result<Option<Value>> {
    tx.query_row(
        &format!(
            "SELECT {RECEIPT_COLUMNS},d.pending,d.rejected FROM stock_receipts
            {DISPOSITION_JOIN} WHERE stock_receipts.run=?1 AND stock_receipts.receipt=?2"
        ),
        params![run, id],
        record,
    )
    .optional()
}

const LOT_HELD_COLUMN: &str = "EXISTS(SELECT 1 FROM stock_scoped_lot_holds h
    WHERE h.run=stock_receipts.run AND h.batch=stock_receipts.lot)";

fn lot_record(row: &Row<'_>) -> rusqlite::Result<Value> {
    let mut lot = record(row)?;
    if let Some(parent) = row.get::<_, Option<String>>(16)? {
        lot["parent_lot_id"] = json!(parent);
    }
    if row.get::<_, bool>(17)? {
        lot["availability"] = json!("held");
    }
    Ok(lot)
}

fn query(
    tx: &Transaction<'_>,
    run: &str,
    action: Action,
    args: &Map<String, Value>,
) -> anyhow::Result<Result<Value, Rejection>> {
    if action == Action::ListInventoryMovements {
        let movement_type = args
            .get("movement_type")
            .and_then(Value::as_str)
            .unwrap_or("receipt");
        if matches!(
            movement_type,
            "issue" | "return" | "transfer" | "receipt_reversal" | "operation_reversal"
        ) {
            if args.contains_key("after_receipt_id") {
                return Ok(Err(Rejection::invalid("after_receipt_id")));
            }
            return Ok(Ok(match movement_type {
                "issue" => crate::reservations::issue_movements(tx, run, args)?,
                "return" => crate::reservations::return_movements(tx, run, args)?,
                "transfer" => crate::transfers::list(tx, run, args)?,
                "receipt_reversal" => crate::receipt_reversals::list(tx, run, args)?,
                _ => crate::operation_reversals::list(tx, run, args)?,
            }));
        }
        if args.contains_key("after_movement_id") {
            return Ok(Err(Rejection::invalid("after_movement_id")));
        }
    }
    let item = args.get("item_id").and_then(Value::as_str);
    let revision = args.get("revision").and_then(Value::as_i64);
    let location = args.get("location").and_then(Value::as_str);
    let fields = match action {
        Action::ListStockLocations => json!({"locations":LOCATIONS}),
        Action::GetLot => {
            let lot = tx
                .query_row(
                    &format!(
                        "SELECT {RECEIPT_COLUMNS},CASE WHEN parent_lot IS NULL THEN d.pending END,d.rejected,
                            parent_lot,{LOT_HELD_COLUMN} FROM stock_available_lots AS stock_receipts {DISPOSITION_JOIN}
                WHERE run=?1 AND lot=?2 AND posted_cursor IS NOT NULL"
                    ),
                    params![run, args["lot_id"].as_str().unwrap()],
                    lot_record,
                )
                .optional()?;
            let Some(lot) = lot else {
                return Ok(Err(reject("LOT_NOT_FOUND", "lot_id")));
            };
            json!({"lot":lot})
        }
        Action::GetStockBalance | Action::GetMaterialAvailability => {
            let unit: Option<String> = tx
                .query_row(
                    "SELECT unit FROM master_items WHERE run=?1 AND item=?2",
                    params![run, item],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(unit) = unit else {
                return Ok(Err(reject("ITEM_NOT_FOUND", "item_id")));
            };
            if let Some(revision) = revision
                && crate::bom::item_revision(tx, run, item.unwrap(), revision)?.is_none()
            {
                return Ok(Err(reject("ITEM_REVISION_NOT_FOUND", "revision")));
            }
            let (on_hand, pending, reserved, held) =
                balance(tx, run, item.unwrap(), revision, location, None)?;
            let mut result = json!({"balance":{"item_id":item,"revision":revision,"location":location,"unit":unit,
                "on_hand":quantity(on_hand),"pending_inspection":quantity(pending),"reserved":quantity(reserved),"available":quantity(on_hand-pending-reserved-held)}});
            if held > 0 {
                result["balance"]["held_unallocated"] = json!(quantity(held));
            }
            result
        }
        _ => {
            let by_lot = action == Action::ListLots
                && args.get("include_split_lots").and_then(Value::as_bool) == Some(true);
            if (by_lot && args.contains_key("after_receipt_id"))
                || (!by_lot && args.contains_key("after_lot_id"))
            {
                return Ok(Err(Rejection::invalid(if by_lot {
                    "after_receipt_id"
                } else {
                    "after_lot_id"
                })));
            }
            let cursor_field = if by_lot {
                "after_lot_id"
            } else {
                "after_receipt_id"
            };
            let sort_column = if by_lot { "lot" } else { "receipt" };
            let after = args
                .get(cursor_field)
                .and_then(Value::as_str)
                .unwrap_or_default();
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20);
            let source = if action == Action::ListLots {
                "stock_available_lots"
            } else {
                "stock_receipts"
            };
            let parent = if action == Action::ListLots {
                "parent_lot"
            } else {
                "NULL"
            };
            let held = if action == Action::ListLots {
                LOT_HELD_COLUMN
            } else {
                "0"
            };
            let mut statement = tx.prepare(&format!(
                "SELECT {RECEIPT_COLUMNS},CASE WHEN {parent} IS NULL THEN d.pending END,d.rejected,
                    {parent},{held} FROM {source} AS stock_receipts {DISPOSITION_JOIN}
                WHERE run=?1 AND {sort_column}>?2 AND posted_cursor IS NOT NULL
                AND (?3 IS NULL OR item=?3) AND (?4 IS NULL OR revision=?4)
                AND (?5 IS NULL OR location=?5) AND (?7 OR {parent} IS NULL)
                ORDER BY {sort_column} LIMIT ?6"
            ))?;
            let mut rows = statement
                .query_map(
                    params![run, after, item, revision, location, limit + 1, by_lot],
                    lot_record,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let next = if rows.len() > limit as usize {
                rows.pop();
                let id = if by_lot { "lot_id" } else { "receipt_id" };
                rows.last().map(|row| row[id].clone())
            } else {
                None
            };
            let mut result = json!({"next_after_receipt_id":null});
            result[if by_lot {
                "next_after_lot_id"
            } else {
                "next_after_receipt_id"
            }] = json!(next);
            result[if action == Action::ListLots {
                "lots"
            } else {
                "movements"
            }] = json!(rows);
            result
        }
    };
    let mut response = fields;
    response["ok"] = json!(true);
    response["run_id"] = json!(run);
    Ok(Ok(response))
}

pub(crate) fn invoke(
    tx: Transaction<'_>,
    run: &str,
    action: Action,
    args: &Map<String, Value>,
    cursor: i64,
    default_receipt_inspection: Option<bool>,
) -> anyhow::Result<Result<Value, Rejection>> {
    for field in [
        "item_id",
        "receipt_id",
        "inspection_id",
        "lot_id",
        "supplier_lot",
        "location",
        "after_receipt_id",
        "after_movement_id",
    ] {
        if args
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|id| !identifier(id))
        {
            return Ok(Err(Rejection::invalid(field)));
        }
    }
    if args
        .get("location")
        .and_then(Value::as_str)
        .is_some_and(|id| !LOCATIONS.contains(&id))
    {
        return Ok(Err(reject("LOCATION_NOT_FOUND", "location")));
    }
    if !matches!(
        action,
        Action::CreateReceipt
            | Action::AssignReceiptTracking
            | Action::PostReceipt
            | Action::ReleaseReceiptInspection
            | Action::RecordReceiptDisposition
    ) {
        return query(&tx, run, action, args);
    }

    let key = args["idempotency_key"].as_str().unwrap();
    let request = json!({"action":action,"arguments":args}).to_string();
    let saved = tx
        .query_row(
            "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
            params![run, key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((original, response)) = saved {
        return Ok(if original == request {
            Ok(serde_json::from_str(&response)?)
        } else {
            Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
        });
    }
    if args["expected_cursor"].as_i64() != Some(cursor) {
        return Ok(Err(reject("VERSION_CONFLICT", "expected_cursor")));
    }
    let receipt = args["receipt_id"].as_str().unwrap();
    if action == Action::RecordReceiptDisposition {
        if let Err(error) = record_disposition(&tx, run, receipt, args, cursor)? {
            return Ok(Err(error));
        }
    } else if action == Action::ReleaseReceiptInspection {
        if !pending_receipt(&tx, run, receipt)? {
            return Ok(Err(reject("RECEIPT_INSPECTION_NOT_PENDING", "receipt_id")));
        }
        let inspection = args["inspection_id"].as_str().unwrap();
        if inspection_used(&tx, run, receipt, inspection)? {
            return Ok(Err(reject(
                "RECEIPT_INSPECTION_ALREADY_USED",
                "inspection_id",
            )));
        }
        let passed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM stock_receipt_inspections link
             JOIN quality_inspection_results q ON q.run=link.run AND q.inspection=link.inspection
             WHERE link.run=?1 AND link.receipt=?2 AND link.inspection=?3 AND q.status='passed'
             AND NOT EXISTS(
                 SELECT 1 FROM stock_receipt_inspections newer
                 JOIN quality_inspection_results result ON result.run=newer.run AND result.inspection=newer.inspection
                 WHERE newer.run=link.run AND newer.receipt=link.receipt AND result.status='failed' AND result.rowid>q.rowid
             ))",
            params![run,receipt,inspection],|row| row.get(0),
        )?;
        if !passed {
            return Ok(Err(reject(
                "RECEIPT_INSPECTION_NOT_PASSED",
                "inspection_id",
            )));
        }
        tx.execute("INSERT INTO stock_receipt_releases (run,receipt,inspection,released_cursor) VALUES (?1,?2,?3,?4)",
            params![run,receipt,inspection,cursor+1])?;
    } else if action == Action::CreateReceipt {
        let item = args["item_id"].as_str().unwrap();
        let revision = args["revision"].as_i64().unwrap();
        let Some((unit, status)) = crate::bom::item_revision(&tx, run, item, revision)? else {
            return Ok(Err(reject("ITEM_REVISION_NOT_FOUND", "revision")));
        };
        if status == "draft" {
            return Ok(Err(reject("ITEM_REVISION_NOT_PUBLISHED", "revision")));
        }
        let Some(amount) = parse_quantity(args["quantity"].as_str().unwrap())
            .filter(|q| unit != "each" || q % QUANTITY_SCALE == 0)
        else {
            return Ok(Err(Rejection::invalid("quantity")));
        };
        let Some(requires_inspection) = args
            .get("requires_inspection")
            .and_then(Value::as_bool)
            .or(default_receipt_inspection)
        else {
            return Ok(Err(Rejection::invalid("requires_inspection")));
        };
        if tx.execute("INSERT INTO stock_receipts (run,receipt,item,revision,unit,quantity,requires_inspection)
            VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(run,receipt) DO NOTHING",
            params![run,receipt,item,revision,unit,amount,requires_inspection])? == 0 {
            return Ok(Err(reject("RECEIPT_ALREADY_EXISTS","receipt_id")));
        }
    } else {
        let Some(row) = read(&tx, run, receipt)? else {
            return Ok(Err(reject("RECEIPT_NOT_FOUND", "receipt_id")));
        };
        if row["status"] == "posted" {
            return Ok(Err(reject("RECEIPT_ALREADY_POSTED", "receipt_id")));
        }
        if action == Action::AssignReceiptTracking {
            let lot = args["lot_id"].as_str().unwrap();
            let assigned: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM stock_receipts
                WHERE run=?1 AND lot=?2 AND receipt<>?3) OR EXISTS(SELECT 1 FROM stock_lot_splits WHERE run=?1 AND child=?2)",
                params![run, lot, receipt],
                |row| row.get(0),
            )?;
            if assigned {
                return Ok(Err(reject("LOT_ALREADY_ASSIGNED", "lot_id")));
            }
            tx.execute("UPDATE stock_receipts SET lot=?3,supplier_lot=?4,location=?5 WHERE run=?1 AND receipt=?2",
                params![run,receipt,lot,args["supplier_lot"].as_str().unwrap(),args["location"].as_str().unwrap()])?;
        } else {
            if row["status"] != "tracked" {
                return Ok(Err(reject("RECEIPT_TRACKING_REQUIRED", "receipt_id")));
            }
            tx.execute(
                "UPDATE stock_receipts SET posted_cursor=?3 WHERE run=?1 AND receipt=?2",
                params![run, receipt, cursor + 1],
            )?;
        }
    }
    let response =
        json!({"ok":true,"run_id":run,"cursor":cursor+1,"receipt":read(&tx,run,receipt)?});
    crate::reservations::finish_write(tx, run, key, &request, response)
}

fn inspection_used(
    tx: &Transaction<'_>,
    run: &str,
    receipt: &str,
    inspection: &str,
) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM stock_receipt_dispositions WHERE run=?1 AND receipt=?2 AND inspection=?3)",
        params![run, receipt, inspection],
        |row| row.get(0),
    )
}

fn record_disposition(
    tx: &Transaction<'_>,
    run: &str,
    receipt: &str,
    args: &Map<String, Value>,
    cursor: i64,
) -> rusqlite::Result<Result<(), Rejection>> {
    let pending = tx
        .query_row(
            "SELECT pending,unit FROM stock_inspected_lots
         WHERE run=?1 AND receipt=?2 AND parent_lot IS NULL AND posted_cursor IS NOT NULL",
            params![run, receipt],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((pending, unit)) = pending.filter(|(pending, _)| *pending > 0) else {
        return Ok(Err(reject("RECEIPT_INSPECTION_NOT_PENDING", "receipt_id")));
    };
    let Some(amount) = parse_quantity(args["quantity"].as_str().unwrap())
        .filter(|amount| unit != "each" || amount % QUANTITY_SCALE == 0)
    else {
        return Ok(Err(Rejection::invalid("quantity")));
    };
    if amount > pending {
        return Ok(Err(reject("RECEIPT_PENDING_QUANTITY_EXCEEDED", "quantity")));
    }
    let inspection = args["inspection_id"].as_str().unwrap();
    if inspection_used(tx, run, receipt, inspection)? {
        return Ok(Err(reject(
            "RECEIPT_INSPECTION_ALREADY_USED",
            "inspection_id",
        )));
    }
    let decision = args["decision"].as_str().unwrap();
    let required_status = if decision == "accept" {
        "passed"
    } else {
        "failed"
    };
    let matches: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM stock_receipt_inspections link
         JOIN quality_inspection_results q ON q.run=link.run AND q.inspection=link.inspection
         WHERE link.run=?1 AND link.receipt=?2 AND link.inspection=?3 AND q.status=?4)",
        params![run, receipt, inspection, required_status],
        |row| row.get(0),
    )?;
    if !matches {
        return Ok(Err(reject(
            "RECEIPT_INSPECTION_RESULT_MISMATCH",
            "inspection_id",
        )));
    }
    tx.execute(
        "INSERT INTO stock_receipt_dispositions(run,receipt,inspection,decision,quantity,cursor)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![run, receipt, inspection, decision, amount, cursor + 1],
    )?;
    Ok(Ok(()))
}

pub(crate) fn pending_receipt(
    tx: &Transaction<'_>,
    run: &str,
    receipt: &str,
) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM stock_inspected_lots s WHERE s.run=?1 AND s.receipt=?2
         AND s.posted_cursor IS NOT NULL AND s.pending>0)",
        params![run, receipt],
        |row| row.get(0),
    )
}

pub(crate) fn balance(
    tx: &Transaction<'_>,
    run: &str,
    item: &str,
    revision: Option<i64>,
    location: Option<&str>,
    lot: Option<&str>,
) -> rusqlite::Result<(i64, i64, i64, i64)> {
    stock_totals(tx, run, item, revision, location, lot, false)
}

fn stock_totals(
    tx: &Transaction<'_>,
    run: &str,
    item: &str,
    revision: Option<i64>,
    location: Option<&str>,
    lot: Option<&str>,
    effective_holds: bool,
) -> rusqlite::Result<(i64, i64, i64, i64)> {
    tx.query_row(
        "WITH positions AS (
            SELECT s.quantity-s.rejected-COALESCE((SELECT SUM(x.quantity-COALESCE(t.quantity,0)) FROM stock_reservations x
             LEFT JOIN stock_effective_return_totals t ON t.run=x.run AND t.reservation=x.reservation
             WHERE x.run=s.run AND x.lot=s.lot AND x.status='issued'),0)
             -COALESCE((SELECT SUM(u.quantity) FROM stock_usage_issues u WHERE u.run=s.run AND u.lot=s.lot),0) AS on_hand,
            s.pending,
            COALESCE((SELECT SUM(x.quantity) FROM stock_reservations x
             WHERE x.run=s.run AND x.lot=s.lot AND x.status IN ('reserved','picked')),0) AS reserved,
            (EXISTS(SELECT 1 FROM stock_scoped_lot_holds h WHERE h.run=s.run AND h.batch=s.lot)
             OR (?6 AND EXISTS(SELECT 1 FROM stock_lot_holds h WHERE h.run=s.run AND h.batch=s.lot))) AS held
            FROM stock_inspected_lots s
            WHERE s.run=?1 AND s.item=?2 AND s.posted_cursor IS NOT NULL
            AND (?3 IS NULL OR s.revision=?3) AND (?4 IS NULL OR s.location=?4)
            AND (?5 IS NULL OR s.lot=?5))
         SELECT COALESCE(SUM(on_hand),0),COALESCE(SUM(pending),0),COALESCE(SUM(reserved),0),
            COALESCE(SUM(CASE WHEN held THEN MAX(0,on_hand-pending-reserved) ELSE 0 END),0)
         FROM positions",
        params![run,item,revision,location,lot,effective_holds],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    )
}

#[derive(Default)]
struct Requirements {
    quantities: std::collections::BTreeMap<(String, i64, String), i64>,
    visited: usize,
}

impl Requirements {
    fn expand(
        &mut self,
        tx: &Transaction<'_>,
        run: &str,
        bom: &Value,
        factor: i64,
        depth: u8,
    ) -> anyhow::Result<Result<(), Rejection>> {
        for (id, component) in bom["components"].as_object().expect("published components") {
            self.visited += 1;
            if self.visited > 1000 || depth > 64 {
                return Ok(Err(reject("BOM_EXPANSION_LIMIT", "work_order")));
            }
            let revision = component["revision"]
                .as_i64()
                .expect("published component revision");
            let unit = component["unit"]
                .as_str()
                .expect("published component unit");
            let Some(per_parent) = parse_quantity(&component["quantity"].to_string()) else {
                return Ok(Err(reject("BOM_QUANTITY_UNSUPPORTED", "work_order")));
            };
            let product = i128::from(factor) * i128::from(per_parent);
            if product % i128::from(QUANTITY_SCALE) != 0 {
                return Ok(Err(reject("BOM_QUANTITY_UNSUPPORTED", "work_order")));
            }
            let Ok(needed) = i64::try_from(product / i128::from(QUANTITY_SCALE)) else {
                return Ok(Err(reject("BOM_QUANTITY_UNSUPPORTED", "work_order")));
            };
            if unit == "each" && needed % QUANTITY_SCALE != 0 {
                return Ok(Err(reject("BOM_QUANTITY_UNSUPPORTED", "work_order")));
            }
            if component["expand_bom"] == true {
                let child = crate::bom::read(tx, run, id, revision)?.expect("published child BOM");
                if let Err(error) =
                    self.expand(tx, run, &serde_json::to_value(child)?, needed, depth + 1)?
                {
                    return Ok(Err(error));
                }
            } else {
                let entry = self
                    .quantities
                    .entry((id.clone(), revision, unit.into()))
                    .or_default();
                let Some(total) = entry.checked_add(needed) else {
                    return Ok(Err(reject("BOM_QUANTITY_UNSUPPORTED", "work_order")));
                };
                *entry = total;
            }
        }
        Ok(Ok(()))
    }
}

fn expanded_order(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    order_quantity: i64,
) -> anyhow::Result<Result<(Value, Requirements), Rejection>> {
    if !identifier(order) {
        return Ok(Err(Rejection::invalid("work_order")));
    }
    let Some(snapshot) = crate::snapshots::load(tx, run, order)? else {
        return Ok(Err(reject("ORDER_SNAPSHOT_NOT_FOUND", "work_order")));
    };
    let mut expansion = Requirements::default();
    if let Err(error) = expansion.expand(
        tx,
        run,
        &snapshot["bom"],
        order_quantity * QUANTITY_SCALE,
        0,
    )? {
        return Ok(Err(error));
    }
    Ok(Ok((snapshot, expansion)))
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct QualifiedSubstitute {
    required_item_id: String,
    qualification_id: String,
}

fn substitute<'a>(
    snapshot: &'a Value,
    item: &str,
    revision: i64,
    unit: &str,
) -> Option<(&'a str, &'a Value)> {
    snapshot["bom"]["components"]
        .as_object()?
        .iter()
        .find_map(|(primary, component)| {
            (component["alternate"]["item_id"] == item
                && component["alternate"]["revision"] == revision
                && component["unit"] == unit)
                .then_some((primary.as_str(), component))
        })
}

pub(crate) struct Demand {
    pub(crate) required: i64,
    members: Vec<(String, i64)>,
}

impl Demand {
    pub(crate) fn committed(
        &self,
        tx: &Transaction<'_>,
        run: &str,
        order: &str,
        issued: bool,
    ) -> rusqlite::Result<i64> {
        self.members.iter().try_fold(0, |sum, (item, revision)| {
            Ok(sum
                + crate::reservations::order_quantity_by_state(
                    tx, run, order, item, *revision, issued,
                )?)
        })
    }
}

fn demand(snapshot: &Value, item: &str, revision: i64, required: i64) -> Demand {
    let mut members = vec![(item.to_owned(), revision)];
    let alternate = &snapshot["bom"]["components"][item]["alternate"];
    if let (Some(item), Some(revision)) = (
        alternate["item_id"].as_str(),
        alternate["revision"].as_i64(),
    ) {
        members.push((item.to_owned(), revision));
    }
    Demand { required, members }
}

pub(crate) fn matches_build_requirements(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    inputs: &mut [crate::mes::MaterialInput],
) -> anyhow::Result<bool> {
    let Ok((snapshot, expansion)) = expanded_order(tx, run, order, 1)? else {
        return Ok(false);
    };
    let mut actual = std::collections::BTreeMap::new();
    for input in inputs {
        let mut key = tx.query_row(
            "SELECT item,revision,unit FROM stock_lot_origins WHERE run=?1 AND lot=?2",
            params![run, input.lot_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        if let Some((primary, component)) = substitute(&snapshot, &key.0, key.1, &key.2) {
            key.0 = primary.into();
            key.1 = component["revision"]
                .as_i64()
                .expect("frozen component revision");
            input.substitute = Some(QualifiedSubstitute {
                required_item_id: primary.into(),
                qualification_id: component["alternate"]["qualification_id"]
                    .as_str()
                    .expect("frozen qualification")
                    .into(),
            });
        }
        *actual.entry(key).or_insert(0_i64) +=
            parse_quantity(&input.quantity).expect("validated material quantity");
    }
    Ok(actual == expansion.quantities)
}

pub(crate) fn material_demand(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    order_quantity: i64,
    item: &str,
    revision: i64,
    unit: &str,
) -> anyhow::Result<Result<Demand, Rejection>> {
    Ok(
        expanded_order(tx, run, order, order_quantity)?.map(|(snapshot, expansion)| {
            let (item, revision) = substitute(&snapshot, item, revision, unit).map_or(
                (item, revision),
                |(primary, component)| {
                    (
                        primary,
                        component["revision"]
                            .as_i64()
                            .expect("frozen component revision"),
                    )
                },
            );
            let required = expansion
                .quantities
                .get(&(item.into(), revision, unit.into()))
                .copied()
                .unwrap_or(0);
            demand(&snapshot, item, revision, required)
        }),
    )
}

pub(crate) fn warehouse_requirements(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    order_quantity: i64,
    available: impl Fn(&str, i64, &str) -> Option<i64>,
) -> anyhow::Result<Result<Value, Rejection>> {
    let (snapshot, expansion) = match expanded_order(tx, run, order, order_quantity)? {
        Ok(data) => data,
        Err(error) => return Ok(Err(error)),
    };
    let mut requirements = Vec::new();
    for ((item, revision, unit), required) in expansion.quantities {
        let group = demand(&snapshot, &item, revision, required);
        let mut free = Some(0);
        let mut assigned = 0;
        for (member, version) in &group.members {
            free = free
                .zip(available(member, *version, &unit))
                .map(|(a, b)| a + b);
            assigned += tx.query_row(
                "SELECT COALESCE(SUM(r.quantity),0)
                 FROM stock_reservations r JOIN stock_inspected_lots s ON s.run=r.run AND s.lot=r.lot
                 WHERE r.run=?1 AND r.work_order=?2 AND s.item=?3 AND s.revision=?4 AND s.unit=?5
                 AND r.status IN ('reserved','picked') AND NOT EXISTS(
                    SELECT 1 FROM stock_effective_lot_holds h WHERE h.run=r.run AND h.batch=r.lot)",
                params![run, order, member, version, unit], |row| row.get::<_, i64>(0),
            )?;
        }
        let issued = group.committed(tx, run, order, true)?;
        requirements.push(json!({"item_id":item,"revision":revision,"unit":unit,
            "required":quantity(required),"available":free.map(quantity),
            "reserved":quantity(assigned),"issued":quantity(issued),
            "shortage":free.map(|free| quantity((required-assigned-issued-free.max(0)).max(0)))}));
    }
    Ok(Ok(json!({"requirements":requirements})))
}

pub(crate) fn requirements(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    order_quantity: i64,
) -> anyhow::Result<Result<Value, Rejection>> {
    requirement_rows(tx, run, order, order_quantity, false)
}

pub(crate) fn planning_requirements(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    order_quantity: i64,
) -> anyhow::Result<Option<Value>> {
    Ok(requirement_rows(tx, run, order, order_quantity, true)?
        .ok()
        .and_then(|mut value| value.as_object_mut()?.remove("requirements")))
}

fn requirement_rows(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    order_quantity: i64,
    require_evidence: bool,
) -> anyhow::Result<Result<Value, Rejection>> {
    let (snapshot, expansion) = match expanded_order(tx, run, order, order_quantity)? {
        Ok(data) => data,
        Err(error) => return Ok(Err(error)),
    };
    let mut requirements = Vec::with_capacity(expansion.quantities.len());
    for ((item, revision, unit), required) in expansion.quantities {
        let group = demand(&snapshot, &item, revision, required);
        let mut available = Some(0);
        let mut usable_reservations = 0;
        for (member, version) in &group.members {
            let (on_hand, pending, reserved, held) = stock_totals(
                tx,
                run,
                member,
                Some(*version),
                None,
                None,
                require_evidence,
            )?;
            let (known, own_reserved) = if require_evidence {
                let known = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM stock_receipts
                     WHERE run=?1 AND item=?2 AND revision=?3 AND unit=?4 AND posted_cursor IS NOT NULL)",
                    params![run, member, version, unit], |row| row.get(0),
                )?;
                let own_reserved: i64 = tx.query_row(
                    "SELECT COALESCE(SUM(r.quantity),0)
                     FROM stock_reservations r JOIN stock_inspected_lots s ON r.run=s.run AND r.lot=s.lot
                     WHERE r.run=?1 AND s.item=?2 AND s.revision=?3 AND s.unit=?4 AND r.work_order=?5
                     AND r.status IN ('reserved','picked') AND NOT EXISTS(
                        SELECT 1 FROM stock_effective_lot_holds h WHERE h.run=s.run AND h.batch=s.lot)",
                    params![run, member, version, unit, order], |row| row.get(0),
                )?;
                (known, own_reserved)
            } else {
                (true, 0)
            };
            usable_reservations += own_reserved;
            available = available
                .filter(|_| known)
                .map(|available| available + on_hand - pending - reserved - held);
        }
        let assigned = if require_evidence {
            usable_reservations
        } else {
            group.committed(tx, run, order, false)?
        };
        let issued = group.committed(tx, run, order, true)?;
        let mut line = json!({"item_id":item,"revision":revision,"unit":unit,"required":quantity(required),
            "available":available.map(quantity),
            "shortage":available.map(|available| quantity((required-assigned-issued-
                if require_evidence { available.max(0) } else { available }).max(0)))});
        if group.members.len() > 1 {
            line["alternate"] = snapshot["bom"]["components"][&item]["alternate"].clone();
        }
        if assigned > 0 {
            line["reserved"] = json!(quantity(assigned));
        }
        if issued > 0 {
            line["issued"] = json!(quantity(issued));
        }
        requirements.push(line);
    }
    Ok(Ok(json!({"ok":true,"run_id":run,"work_order":order,
        "snapshot_fingerprint":snapshot["fingerprint"],"requirements":requirements})))
}
