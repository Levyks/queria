CREATE EXTENSION citext;
CREATE SCHEMA lab;
CREATE TYPE change_state AS ENUM ('Pending', 'gave up');
CREATE TYPE lab.meter AS ENUM ('a');
CREATE TYPE mood AS ENUM ('good');
CREATE DOMAIN email AS citext CHECK (VALUE LIKE '%@%');

CREATE TABLE meter_boxes (
    id bigserial PRIMARY KEY,
    asset_no varchar(50) UNIQUE,
    type varchar(10) NOT NULL
);
COMMENT ON TABLE meter_boxes IS 'Where meters are.';
COMMENT ON COLUMN meter_boxes.asset_no IS 'The number on the plate.';

CREATE TABLE meters (
    id varchar(32) PRIMARY KEY,
    box_no varchar(50) REFERENCES meter_boxes(asset_no),
    old_box bigint REFERENCES meter_boxes(id),
    kwh numeric(12, 3),
    active boolean NOT NULL DEFAULT TRUE,
    seen timestamptz(3),
    local timestamp,
    settings jsonb NOT NULL DEFAULT '{}',
    extra jsonb,
    tags text[] NOT NULL DEFAULT '{}',
    location point,
    size integer NOT NULL
);

CREATE TABLE changes (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    meter_id varchar(32) NOT NULL REFERENCES meters(id),
    state change_state NOT NULL DEFAULT 'Pending',
    before change_state[] NOT NULL DEFAULT '{}',
    kind lab.meter,
    mood mood,
    body bytea,
    CONSTRAINT meter FOREIGN KEY (meter_id) REFERENCES meters(id)
);

CREATE TABLE lab.changes (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    state change_state,
    contact email,
    hours numeric GENERATED ALWAYS AS (1.5) STORED
);

CREATE TABLE readings (at date NOT NULL, value real NOT NULL) PARTITION BY RANGE (at);
CREATE TABLE readings_2026 PARTITION OF readings FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
