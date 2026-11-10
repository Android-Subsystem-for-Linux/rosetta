CREATE TABLE usage (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    packages INTEGER NOT NULL CHECK (packages >= 0)
) STRICT;
INSERT INTO usage VALUES (1, 0, 0);

CREATE TABLE packages (
    id INTEGER PRIMARY KEY,
    group_key TEXT NOT NULL CHECK (length(group_key) = 32),
    content_key TEXT NOT NULL CHECK (length(content_key) = 32),
    payload BLOB NOT NULL CHECK (length(payload) BETWEEN 1 AND 1048576),
    bytes INTEGER NOT NULL CHECK (bytes = length(payload)),
    touched INTEGER NOT NULL,
    UNIQUE (group_key, content_key)
) STRICT;
CREATE INDEX eviction ON packages (touched, id);

CREATE TRIGGER package_insert AFTER INSERT ON packages BEGIN
    UPDATE usage SET bytes = bytes + NEW.bytes, packages = packages + 1 WHERE id = 1;
END;
CREATE TRIGGER package_update AFTER UPDATE OF bytes ON packages BEGIN
    UPDATE usage SET bytes = bytes + NEW.bytes - OLD.bytes WHERE id = 1;
END;
CREATE TRIGGER package_delete AFTER DELETE ON packages BEGIN
    UPDATE usage SET bytes = bytes - OLD.bytes, packages = packages - 1 WHERE id = 1;
END;
PRAGMA user_version = 1;
