CREATE TABLE changes (
    seq BIGINT PRIMARY KEY AUTO_INCREMENT,
    meter_id VARCHAR(32) NOT NULL,
    state ENUM('Pending', 'gave up') NOT NULL DEFAULT 'Pending',
    body BLOB,
    FOREIGN KEY (meter_id) REFERENCES meters(id)
);
ALTER TABLE meters DROP COLUMN size;
CREATE VIEW active_meters AS SELECT id, kwh FROM meters WHERE active;
