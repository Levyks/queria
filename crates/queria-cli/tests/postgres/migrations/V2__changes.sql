ALTER TABLE meters DROP COLUMN size;
CREATE VIEW active_meters AS SELECT id, kwh FROM meters WHERE active;
