USE dolphin;

ALTER TABLE column_types
    ADD COLUMN ipv4_value INET4,
    ADD COLUMN ipv6_value INET6,
    ADD COLUMN uuid_value UUID;

UPDATE column_types
SET ipv4_value = '192.0.2.1',
    ipv6_value = '2001:db8::1',
    uuid_value = '00000000-0000-4000-8000-000000000001'
WHERE id = 1;
