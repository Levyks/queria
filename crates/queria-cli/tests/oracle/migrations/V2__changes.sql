-- Names in quotes keep their letters.
CREATE TABLE "Readings" (
    "At" DATE NOT NULL,
    "lower" NUMBER NOT NULL,
    doubled NUMBER GENERATED ALWAYS AS ("lower" * 2) VIRTUAL
);
CREATE TABLE "exact" (id INTEGER PRIMARY KEY);

CREATE OR REPLACE TRIGGER meters_seen BEFORE INSERT ON meters FOR EACH ROW
BEGIN
    :new.seen := NVL(:new.seen, SYSTIMESTAMP);
END;
/

ALTER TABLE meters DROP COLUMN size_mm;
CREATE VIEW active_meters AS SELECT id, kwh FROM meters WHERE active = 1;
