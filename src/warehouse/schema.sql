CREATE TABLE IF NOT EXISTS warehouse_commit_minutes (
    run TEXT NOT NULL,
    through_cursor INTEGER NOT NULL,
    minute INTEGER NOT NULL,
    PRIMARY KEY (run,through_cursor)
);

CREATE TABLE IF NOT EXISTS warehouse_advancing (
    run TEXT PRIMARY KEY,
    minute INTEGER NOT NULL
);

CREATE TRIGGER IF NOT EXISTS warehouse_stamp_commit
AFTER UPDATE OF cursor ON scenario_runs
WHEN NEW.cursor>OLD.cursor AND EXISTS(
    SELECT 1 FROM scenario_definitions d
    WHERE d.id=NEW.scenario AND d.version=NEW.version
      AND json_type(d.definition,'$.warehouse_plan')='object'
)
BEGIN
    INSERT INTO warehouse_commit_minutes(run,through_cursor,minute)
    VALUES (NEW.id, NEW.cursor, COALESCE(
        (SELECT minute FROM warehouse_advancing WHERE run=NEW.id),
        (SELECT json_extract(state,'$.timeline.clock') FROM des_runs WHERE run=NEW.id),
        0
    ));
END;

CREATE TABLE IF NOT EXISTS warehouse_event_postings (
    run TEXT NOT NULL,
    event_cursor INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    minute INTEGER NOT NULL,
    status TEXT NOT NULL,
    reference TEXT NOT NULL,
    PRIMARY KEY(run,event_cursor,ordinal)
);

CREATE TABLE IF NOT EXISTS warehouse_cycle_count_freezes (
    run TEXT NOT NULL,
    count_id TEXT NOT NULL,
    site TEXT NOT NULL,
    minute INTEGER NOT NULL,
    confirmation_cursor INTEGER NOT NULL,
    counted INTEGER NOT NULL,
    book INTEGER,
    physical_variance INTEGER,
    movements_before_count INTEGER,
    book_variance INTEGER,
    status TEXT NOT NULL,
    PRIMARY KEY (run, count_id)
);
