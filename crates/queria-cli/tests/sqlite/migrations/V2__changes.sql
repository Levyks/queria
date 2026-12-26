CREATE TABLE changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    meter_id TEXT NOT NULL REFERENCES meters(id),
    hours REAL NOT NULL,
    days REAL GENERATED ALWAYS AS (hours / 24) VIRTUAL
);

CREATE TABLE "Meter tags" (
    meter_id TEXT NOT NULL REFERENCES meters,
    tag TEXT NOT NULL,
    PRIMARY KEY (meter_id, tag)
) WITHOUT ROWID;

ALTER TABLE meters DROP COLUMN size;

CREATE VIEW active_meters AS
    SELECT id, kwh, (SELECT COUNT(*) FROM changes WHERE meter_id = m.id) AS changes, 1 AS one
    FROM meters m WHERE active;

CREATE VIRTUAL TABLE notes USING fts5(title, body);
