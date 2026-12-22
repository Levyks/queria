CREATE TABLE meter_boxes (
    id BIGINT PRIMARY KEY AUTO_INCREMENT,
    asset_no VARCHAR(50) UNIQUE COMMENT 'The number on the plate.',
    `type` VARCHAR(10) NOT NULL
) COMMENT 'Where meters are.';
CREATE TABLE meters (
    id VARCHAR(32) PRIMARY KEY,
    box_no VARCHAR(50),
    old_box BIGINT,
    kwh DECIMAL(12,3),
    active TINYINT(1) NOT NULL DEFAULT TRUE,
    size INT UNSIGNED NOT NULL,
    seen DATETIME(3),
    CONSTRAINT a FOREIGN KEY (box_no) REFERENCES meter_boxes(asset_no),
    CONSTRAINT b FOREIGN KEY (old_box) REFERENCES meter_boxes(id)
);
