ALTER TABLE meters DROP COLUMN size;
GO
CREATE VIEW active_meters AS
    SELECT id, kwh, (SELECT COUNT(*) FROM changes WHERE meter_id = m.id) AS changes
    FROM meters m WHERE active = 1;
