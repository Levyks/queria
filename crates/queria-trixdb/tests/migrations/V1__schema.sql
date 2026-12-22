CREATE TABLE boxes (
    id VARCHAR(32) PRIMARY KEY,
    street VARCHAR(100) NOT NULL
);

CREATE TABLE meters (
    id VARCHAR(32) PRIMARY KEY,
    asset_no VARCHAR(50),
    model VARCHAR(50) NOT NULL,
    box_id VARCHAR(32),
    phases BIGINT NOT NULL DEFAULT 1,
    active TINYINT(1) NOT NULL DEFAULT TRUE,
    CONSTRAINT meters_box FOREIGN KEY (box_id) REFERENCES boxes(id)
);

-- A semicolon in text; and a statement after it.
CREATE TABLE changes (
    seq BIGINT PRIMARY KEY AUTO_INCREMENT,
    meter_id VARCHAR(32) NOT NULL,
    state VARCHAR(16) NOT NULL,
    attempts BIGINT NOT NULL DEFAULT 0,
    delivery VARCHAR(32) UNIQUE,
    is_async TINYINT(1) NOT NULL DEFAULT FALSE,
    at DATETIME(6) NOT NULL,
    CONSTRAINT changes_meter FOREIGN KEY (meter_id) REFERENCES meters(id)
);

CREATE TABLE settings (
    name VARCHAR(64) PRIMARY KEY,
    body VARCHAR(200) NOT NULL,
    created BIGINT NOT NULL,
    updated BIGINT NOT NULL
);
