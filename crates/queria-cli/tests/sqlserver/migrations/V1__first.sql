CREATE TABLE meter_boxes (
    id BIGINT IDENTITY PRIMARY KEY,
    asset_no VARCHAR(50) NOT NULL UNIQUE,
    type VARCHAR(10) NOT NULL
);
EXEC sp_addextendedproperty 'MS_Description', 'Where meters are.',
    'SCHEMA', 'dbo', 'TABLE', 'meter_boxes';
EXEC sp_addextendedproperty 'MS_Description', 'The number on the plate.',
    'SCHEMA', 'dbo', 'TABLE', 'meter_boxes', 'COLUMN', 'asset_no';

CREATE TABLE meters (
    id VARCHAR(32) PRIMARY KEY,
    box_no VARCHAR(50) REFERENCES meter_boxes(asset_no),
    old_box BIGINT REFERENCES meter_boxes(id),
    kwh DECIMAL(12, 3),
    price MONEY,
    active BIT NOT NULL DEFAULT 1,
    seen DATETIMEOFFSET(3),
    local DATETIME2,
    settings NVARCHAR(MAX) NOT NULL DEFAULT '{}' CHECK (ISJSON(settings) = 1),
    extra NVARCHAR(MAX) CHECK (ISJSON(extra) > 0),
    location GEOGRAPHY,
    size INT NOT NULL
);
GO
CREATE SCHEMA lab;
GO
CREATE TABLE changes (
    seq BIGINT IDENTITY PRIMARY KEY,
    meter_id VARCHAR(32) NOT NULL REFERENCES meters(id),
    state VARCHAR(10) NOT NULL DEFAULT 'pending',
    body VARBINARY(MAX),
    hours FLOAT NOT NULL,
    days AS hours / 24,
    version ROWVERSION
);

CREATE TABLE lab.changes (
    id UNIQUEIDENTIFIER PRIMARY KEY DEFAULT NEWID(),
    day DATE,
    clock TIME
);

CREATE TABLE [Meter tags] (
    meter_id VARCHAR(32) NOT NULL REFERENCES meters(id),
    tag NVARCHAR(20) NOT NULL,
    PRIMARY KEY (tag, meter_id)
);

-- The server fills in the times, and keeps the past in a table that isn't for the app.
CREATE TABLE prices (
    code CHAR(3) PRIMARY KEY,
    amount DECIMAL(9, 2) NOT NULL,
    valid_from DATETIME2 GENERATED ALWAYS AS ROW START NOT NULL,
    valid_to DATETIME2 GENERATED ALWAYS AS ROW END NOT NULL,
    PERIOD FOR SYSTEM_TIME (valid_from, valid_to)
) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.old_prices));
