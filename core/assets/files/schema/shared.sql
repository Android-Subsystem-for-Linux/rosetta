-- rosetta.db 中由 Sentry 写入、由 Supervisor 在容器删除时清理的表。
-- Supervisor(Room 建库回调)与 Sentry(Go 的缓存与文件元数据存储)都执行这份
-- 文件;语句幂等,哪一方先打开数据库都可以。每条语句以行尾分号结束,
-- 以 "--" 开头的行是注释。

CREATE TABLE IF NOT EXISTS native_cache_objects (
    container_id TEXT NOT NULL,
    group_key TEXT NOT NULL,
    object_key TEXT NOT NULL,
    relative_path TEXT NOT NULL,
    byte_size INTEGER NOT NULL CHECK (byte_size >= 0),
    last_access_ms INTEGER NOT NULL,
    PRIMARY KEY (container_id, group_key, object_key)
);
CREATE INDEX IF NOT EXISTS native_cache_objects_lru
    ON native_cache_objects (container_id, last_access_ms);
CREATE INDEX IF NOT EXISTS native_cache_objects_global_lru
    ON native_cache_objects (last_access_ms);

CREATE TABLE IF NOT EXISTS file_inodes (
    container_id TEXT NOT NULL,
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    gid INTEGER NOT NULL,
    mode INTEGER NOT NULL,
    access_acl BLOB,
    default_acl BLOB,
    metadata_ctime_ns INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (container_id, host_dev, host_ino)
);
CREATE TABLE IF NOT EXISTS file_xattrs (
    container_id TEXT NOT NULL,
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    name TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (container_id, host_dev, host_ino, name),
    FOREIGN KEY (container_id, host_dev, host_ino)
        REFERENCES file_inodes (container_id, host_dev, host_ino) ON DELETE CASCADE
);
