CREATE TABLE meter_boxes (
    id INTEGER PRIMARY KEY,
    asset_no VARCHAR(50) UNIQUE,
    type TEXT NOT NULL
);

CREATE TABLE meters (
    id TEXT PRIMARY KEY,
    box_no VARCHAR(50) REFERENCES meter_boxes(asset_no),
    old_box INTEGER REFERENCES meter_boxes,
    kwh DECIMAL(12, 3),
    active BOOLEAN NOT NULL DEFAULT TRUE,
    seen DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
    day DATE,
    settings JSON NOT NULL DEFAULT '{}',
    body BLOB,
    anything,
    size INTEGER NOT NULL
);

CREATE TRIGGER no_empty_types BEFORE INSERT ON meter_boxes WHEN NEW.type = ''
BEGIN
    SELECT RAISE(ABORT, 'a box has a type; none was given');
END;
