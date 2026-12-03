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

CREATE TABLE edit_items (
    tenant_id INT NOT NULL,
    item_id INT NOT NULL,
    `display``name` VARCHAR(40) DEFAULT 'new',
    quantity INT UNSIGNED NOT NULL DEFAULT 0,
    amount DECIMAL(8,2) DEFAULT 0,
    payload VARBINARY(16),
    document JSON,
    stamp TIMESTAMP(6) NULL,
    calculated BIGINT GENERATED ALWAYS AS (quantity * 2) STORED,
    PRIMARY KEY (tenant_id, item_id)
) ENGINE=InnoDB;

INSERT INTO edit_items (tenant_id, item_id, `display``name`, quantity, amount, payload, document, stamp) VALUES
    (1, 1, 'One', 2, 1.25, X'00FF', '{"x":1}', '2024-01-02 03:04:05.123456'),
    (1, 2, 'Two', 3, 2.50, NULL, NULL, NULL),
    (2, 1, 'Other tenant', 4, 3.75, NULL, NULL, NULL);

CREATE TABLE edit_unique (code VARCHAR(20) UNIQUE, note VARCHAR(40)) ENGINE=InnoDB;
INSERT INTO edit_unique VALUES ('one', 'Unique row'), (NULL, 'No identity'), (NULL, 'No identity');

CREATE TABLE edit_keyless (note VARCHAR(40)) ENGINE=InnoDB;
CREATE TABLE edit_nontransactional (id INT PRIMARY KEY) ENGINE=MyISAM;
