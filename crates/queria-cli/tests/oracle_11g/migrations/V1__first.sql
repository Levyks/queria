-- Numbers come from a sequence and a trigger, as there are no identity columns.
CREATE SEQUENCE racks_seq;
CREATE TABLE racks (
    id NUMBER PRIMARY KEY,
    asset_no VARCHAR2(50) UNIQUE
);
CREATE TRIGGER racks_id BEFORE INSERT ON racks FOR EACH ROW
BEGIN
    IF :new.id IS NULL THEN
        SELECT racks_seq.NEXTVAL INTO :new.id FROM dual;
    END IF;
END;
/

CREATE SEQUENCE changes_seq;
CREATE TABLE changes (
    seq NUMBER(18) PRIMARY KEY,
    rack_id NUMBER NOT NULL REFERENCES racks(id),
    code VARCHAR2(20) NOT NULL,
    settings CLOB NOT NULL
);
CREATE TRIGGER changes_seq BEFORE INSERT ON changes FOR EACH ROW
BEGIN
    :new.seq := changes_seq.NEXTVAL;
    :new.code := UPPER(:new.code);
END;
/
