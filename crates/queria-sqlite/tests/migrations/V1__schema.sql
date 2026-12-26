CREATE TABLE boxes (
    id VARCHAR(32) PRIMARY KEY,
    street VARCHAR(100) NOT NULL
);

CREATE TABLE meters (
    id VARCHAR(32) PRIMARY KEY,
    asset_no VARCHAR(50),
    model VARCHAR(50) NOT NULL,
    box_id VARCHAR(32) REFERENCES boxes,
    phases INTEGER NOT NULL DEFAULT 1,
    active BOOLEAN NOT NULL DEFAULT TRUE
);

-- A semicolon in text; and a statement after it.
CREATE TABLE changes (
    seq INTEGER PRIMARY KEY,
    meter_id VARCHAR(32) NOT NULL REFERENCES meters(id),
    state VARCHAR(16) NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    delivery VARCHAR(32) UNIQUE,
    is_async BOOLEAN NOT NULL DEFAULT FALSE,
    at DATETIME NOT NULL
);

CREATE TABLE settings (
    name VARCHAR(64) PRIMARY KEY,
    body VARCHAR(200) NOT NULL,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL
);
