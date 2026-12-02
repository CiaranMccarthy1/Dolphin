USE dolphin;

CREATE TABLE big_table (
    id INT UNSIGNED PRIMARY KEY,
    category INT NOT NULL,
    label VARCHAR(32) NOT NULL,
    reading DOUBLE NULL
);

INSERT INTO big_table (id, category, label, reading)
WITH digits AS (
    SELECT 0 AS n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3
    UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6
    UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9
),
numbers AS (
    SELECT 1 + a.n + 10*b.n + 100*c.n + 1000*d.n + 10000*e.n + 100000*f.n AS id
    FROM digits a CROSS JOIN digits b CROSS JOIN digits c
    CROSS JOIN digits d CROSS JOIN digits e CROSS JOIN digits f
    WHERE f.n < 5
)
SELECT id, MOD(id, 100), CONCAT('row-', id), IF(MOD(id, 17) = 0, NULL, id / 100.0)
FROM numbers
ORDER BY id;
