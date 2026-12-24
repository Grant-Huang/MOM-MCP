WITH issues AS (
    SELECT r.reservation,s.item,s.revision,s.unit,i.issued_cursor,r.quantity,
        COALESCE((SELECT t.destination FROM stock_whole_transfers t
          WHERE t.run=r.run AND t.lot=r.lot AND t.posted_cursor<i.issued_cursor
          ORDER BY t.posted_cursor DESC LIMIT 1),s.location) AS location
    FROM stock_operation_issues i
    JOIN stock_reservations r ON r.run=i.run AND r.reservation=i.reservation
    JOIN stock_lot_origins s ON s.run=r.run AND s.lot=r.lot
    WHERE i.run=?1
), transfers AS (
    SELECT s.item,s.revision,s.unit,t.source,t.destination,t.quantity,t.posted_cursor
    FROM stock_transfers t
    JOIN stock_lot_origins s ON s.run=t.run AND s.lot=t.lot
    WHERE t.run=?1 AND t.posted_cursor IS NOT NULL
), ledger(item,revision,unit,location,amount,cursor,kind) AS (
    SELECT item,revision,unit,location,quantity,posted_cursor,'receipt'
    FROM stock_receipts WHERE run=?1 AND posted_cursor IS NOT NULL
    UNION ALL
    SELECT s.item,s.revision,s.unit,s.location,-d.quantity,d.cursor,'adjustment'
    FROM stock_receipt_dispositions d
    JOIN stock_receipts s ON s.run=d.run AND s.receipt=d.receipt
    WHERE d.run=?1 AND d.decision='reject' AND s.posted_cursor IS NOT NULL
    UNION ALL
    SELECT s.item,s.revision,s.unit,s.location,-s.quantity,r.reversed_cursor,'receipt_reversal'
    FROM stock_receipt_reversals r
    JOIN stock_receipts s ON s.run=r.run AND s.receipt=r.receipt WHERE r.run=?1
    UNION ALL
    SELECT item,revision,unit,location,-quantity,issued_cursor,'issue' FROM issues
    UNION ALL
    SELECT s.item,s.revision,s.unit,u.location,-u.quantity,u.posted_cursor,'issue'
    FROM stock_usage_issues u JOIN stock_lot_origins s ON s.run=u.run AND s.lot=u.lot
    WHERE u.run=?1
    UNION ALL
    SELECT i.item,i.revision,i.unit,i.location,t.quantity,t.returned_cursor,'return'
    FROM stock_operation_returns t JOIN issues i ON i.reservation=t.reservation WHERE t.run=?1
    UNION ALL
    SELECT s.item,s.revision,s.unit,r.location,
        CASE WHEN r.kind='issue' THEN r.quantity ELSE -r.quantity END,r.reversed_cursor,r.kind || '_reversal'
    FROM stock_operation_reversals r JOIN stock_lot_origins s ON s.run=r.run AND s.lot=r.lot
    WHERE r.run=?1
    UNION ALL
    SELECT item,revision,unit,source,-quantity,posted_cursor,'transfer_out' FROM transfers
    UNION ALL
    SELECT item,revision,unit,destination,quantity,posted_cursor,'transfer_in' FROM transfers
)
SELECT l.item,l.revision,l.unit,l.location,l.amount,l.kind,l.cursor,(
    SELECT m.minute FROM warehouse_commit_minutes m
    WHERE m.run=?1 AND m.through_cursor>=l.cursor
    ORDER BY m.through_cursor LIMIT 1
) FROM ledger l
ORDER BY l.item,l.revision,l.unit,l.location,l.cursor,l.kind
