CREATE TABLE boxes (
    id VARCHAR(32) PRIMARY KEY,
    street NVARCHAR(100) NOT NULL
);
CREATE TABLE meters (
    id VARCHAR(32) PRIMARY KEY,
    -- A plain UNIQUE would allow only one NULL.
    asset_no VARCHAR(50),
    model NVARCHAR(20) NOT NULL,
    box_id VARCHAR(32) REFERENCES boxes(id),
    phases INT NOT NULL DEFAULT 1,
    active BIT NOT NULL DEFAULT 1,
    INDEX meters_asset_no UNIQUE (asset_no) WHERE asset_no IS NOT NULL
);
CREATE TABLE changes (
    seq BIGINT IDENTITY PRIMARY KEY,
    meter_id VARCHAR(32) NOT NULL,
    state VARCHAR(10) NOT NULL,
    attempts SMALLINT NOT NULL DEFAULT 0,
    delivery NVARCHAR(MAX),
    is_async BIT NOT NULL DEFAULT 0,
    at DATETIME2 NOT NULL,
    CONSTRAINT changes_meter FOREIGN KEY (meter_id) REFERENCES meters(id)
);
GO
CREATE TABLE settings (
    name NVARCHAR(100) PRIMARY KEY,
    body NVARCHAR(MAX) NOT NULL,
    created BIGINT NOT NULL,
    updated BIGINT NOT NULL
);
