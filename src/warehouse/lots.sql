WITH lot_positions AS (
    SELECT s.item,s.revision,s.unit,s.location,s.lot,
        s.quantity-s.rejected-COALESCE((
            SELECT SUM(r.quantity-COALESCE(t.quantity,0))
            FROM stock_reservations r
            LEFT JOIN stock_effective_return_totals t ON t.run=r.run AND t.reservation=r.reservation
            WHERE r.run=s.run AND r.lot=s.lot AND r.status='issued'
        ),0)-COALESCE((SELECT SUM(u.quantity) FROM stock_usage_issues u WHERE u.run=s.run AND u.lot=s.lot),0) AS on_hand,
        s.pending,
        COALESCE((SELECT SUM(r.quantity) FROM stock_reservations r
            WHERE r.run=s.run AND r.lot=s.lot AND r.status IN ('reserved','picked')),0) AS reserved,
        EXISTS(SELECT 1 FROM stock_effective_lot_holds h WHERE h.run=s.run AND h.batch=s.lot) AS held,
        (SELECT m.minute FROM warehouse_commit_minutes m WHERE m.run=s.run AND m.through_cursor>=s.posted_cursor
            ORDER BY m.through_cursor LIMIT 1) AS arrival_minute
    FROM stock_inspected_lots s WHERE s.run=?1 AND s.posted_cursor IS NOT NULL
)
SELECT item,revision,unit,location,lot,on_hand,reserved,
    pending+CASE WHEN held THEN MAX(0,on_hand-pending-reserved) ELSE 0 END,
    arrival_minute,pending,held,
    (SELECT json_group_array(work_order) FROM (
        SELECT DISTINCT r.work_order FROM stock_reservations r
        LEFT JOIN stock_effective_return_totals t ON t.run=r.run AND t.reservation=r.reservation
        WHERE r.run=?1 AND r.lot=lot_positions.lot AND (r.status IN ('reserved','picked')
            OR (r.status='issued' AND r.quantity>COALESCE(t.quantity,0)))
        ORDER BY r.work_order
    )) AS affected_orders
FROM lot_positions ORDER BY item,revision,unit,location,lot
