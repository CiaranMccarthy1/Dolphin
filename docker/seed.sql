ALTER DATABASE dolphin CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
USE dolphin;
SET NAMES utf8mb4;

CREATE TABLE departments (
    id INT PRIMARY KEY,
    name VARCHAR(100) NOT NULL UNIQUE
);

CREATE TABLE employees (
    id INT PRIMARY KEY,
    department_id INT NOT NULL,
    first_name VARCHAR(80) NOT NULL,
    last_name VARCHAR(80) NOT NULL,
    hired_on DATE NOT NULL,
    salary DECIMAL(10, 2) NOT NULL,
    FOREIGN KEY (department_id) REFERENCES departments (id)
);

INSERT INTO departments (id, name) VALUES (1, 'Engineering'), (2, 'Design');
INSERT INTO employees (id, department_id, first_name, last_name, hired_on, salary) VALUES
    (1, 1, 'Ada', 'Lovelace', '2022-01-10', 95000.00),
    (2, 1, 'Grace', 'Hopper', '2023-02-14', 98000.00),
    (3, 2, 'Sofía', 'García', '2024-06-03', 85000.00);

CREATE TABLE column_types (
    id INT PRIMARY KEY,
    tiny_value TINYINT,
    small_value SMALLINT,
    medium_value MEDIUMINT,
    int_value INT,
    big_value BIGINT,
    unsigned_value BIGINT UNSIGNED,
    decimal_value DECIMAL(20, 6),
    float_value FLOAT,
    double_value DOUBLE,
    bit_value BIT(8),
    bool_value BOOLEAN,
    date_value DATE,
    time_value TIME(6),
    datetime_value DATETIME(6),
    timestamp_value TIMESTAMP(6) NULL DEFAULT NULL,
    year_value YEAR,
    char_value CHAR(4),
    varchar_value VARCHAR(100),
    tinytext_value TINYTEXT,
    text_value TEXT,
    mediumtext_value MEDIUMTEXT,
    longtext_value LONGTEXT,
    binary_value BINARY(4),
    varbinary_value VARBINARY(16),
    tinyblob_value TINYBLOB,
    blob_value BLOB,
    mediumblob_value MEDIUMBLOB,
    longblob_value LONGBLOB,
    enum_value ENUM('draft', 'active'),
    set_value SET('read', 'write'),
    json_value JSON,
    geometry_value GEOMETRY,
    point_value POINT,
    linestring_value LINESTRING,
    polygon_value POLYGON,
    multipoint_value MULTIPOINT,
    multilinestring_value MULTILINESTRING,
    multipolygon_value MULTIPOLYGON,
    geometrycollection_value GEOMETRYCOLLECTION
);

INSERT INTO column_types VALUES (
    1,
    -8, -32000, -8000000, -2000000000, -9223372036854775808, 18446744073709551615,
    12345678901234.567890, 1.25, 3.141592653589793, b'10100101', TRUE,
    '2024-02-29', '-32:15:00.123456', '2024-02-29 12:34:56.123456',
    '2024-02-29 12:34:56.123456', 2024,
    'code', 'Dún Laoghaire 🐬', 'short', 'line one\nline two', 'medium text', 'long text',
    X'00FF0041', X'F09F90AC', X'00FF', X'00010203', X'040506', X'070809',
    'active', 'read,write', JSON_OBJECT('name', 'Dolphin', 'active', TRUE),
    ST_GeomFromText('POINT(0 0)'),
    ST_GeomFromText('POINT(1 2)'),
    ST_GeomFromText('LINESTRING(0 0,1 1)'),
    ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 0))'),
    ST_GeomFromText('MULTIPOINT(0 0,1 1)'),
    ST_GeomFromText('MULTILINESTRING((0 0,1 1),(2 2,3 3))'),
    ST_GeomFromText('MULTIPOLYGON(((0 0,2 0,2 2,0 0)))'),
    ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 2),LINESTRING(0 0,1 1))')
);
INSERT INTO column_types (id) VALUES (2);

CREATE INDEX employee_names ON employees (last_name, first_name);
CREATE VIEW employee_names_view AS SELECT id, first_name, last_name FROM employees;
CREATE PROCEDURE employee_count() SELECT COUNT(*) FROM employees;
CREATE TRIGGER employees_positive_salary BEFORE INSERT ON employees
    FOR EACH ROW SET NEW.salary = ABS(NEW.salary);
CREATE EVENT employee_catalog_event ON SCHEDULE EVERY 1 DAY DISABLE
    DO SET @employee_catalog_event = 1;
