USE dolphin;

CREATE TABLE inspector_parent (
    tenant_id INT NOT NULL,
    parent_id INT NOT NULL,
    PRIMARY KEY (tenant_id, parent_id)
);

CREATE TABLE `inspector``items` (
    tenant_id INT NOT NULL,
    item_id INT NOT NULL,
    parent_id INT NOT NULL,
    `label``text` VARCHAR(40) NOT NULL DEFAULT 'new' COMMENT 'Item label',
    doubled INT GENERATED ALWAYS AS (item_id * 2) STORED,
    PRIMARY KEY (tenant_id, item_id),
    KEY inspector_label (`label``text`, item_id),
    CONSTRAINT inspector_parent_fk FOREIGN KEY (tenant_id, parent_id)
        REFERENCES inspector_parent (tenant_id, parent_id) ON DELETE CASCADE
);

CREATE TRIGGER inspector_insert BEFORE INSERT ON `inspector``items`
    FOR EACH ROW SET NEW.`label``text` = TRIM(NEW.`label``text`);

INSERT INTO inspector_parent VALUES (1, 10), (2, 20);
INSERT INTO `inspector``items` (tenant_id, item_id, parent_id, `label``text`) VALUES
    (1, 1, 10, 'zeta'), (1, 2, 10, 'a; b'), (1, 3, 10, 'zeta'), (2, 1, 20, 'alpha');

CREATE TABLE inspector_partitions (id INT NOT NULL PRIMARY KEY)
    PARTITION BY RANGE (id) (
        PARTITION p_small VALUES LESS THAN (100),
        PARTITION p_rest VALUES LESS THAN MAXVALUE
    );
INSERT INTO inspector_partitions VALUES (10), (100);

CREATE VIEW inspector_view AS SELECT id FROM inspector_partitions;
