-- rosetta.db 中由同源 FileBackend 写入的表；属性按真实 inode 共享。
-- Supervisor(Room 建库回调)与 FileBackend(Go 文件后端)都执行这份
-- 文件;语句幂等,哪一方先打开数据库都可以。每条语句以行尾分号结束,
-- 以 "--" 开头的行是注释。

CREATE TABLE IF NOT EXISTS file_ownership (
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    uid INTEGER,
    gid INTEGER,
    PRIMARY KEY (host_dev, host_ino),
    CHECK (uid IS NOT NULL OR gid IS NOT NULL),
    CHECK (uid IS NULL OR (uid >= 0 AND uid < 4294967295)),
    CHECK (gid IS NULL OR (gid >= 0 AND gid < 4294967295))
);
CREATE TABLE IF NOT EXISTS file_xattrs (
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    name TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (host_dev, host_ino, name)
);
CREATE TABLE IF NOT EXISTS file_links (
    object_id TEXT NOT NULL PRIMARY KEY,
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    link_count INTEGER NOT NULL CHECK (link_count > 0),
    UNIQUE (host_dev, host_ino)
);

-- 未完成文件操作的恢复记录。仅 FileBackend 解释内容,完成后删除。
CREATE TABLE IF NOT EXISTS file_operations (
    operation_id TEXT NOT NULL PRIMARY KEY,
    kind INTEGER NOT NULL CHECK (kind >= 1 AND kind <= 6),
    committed INTEGER NOT NULL CHECK (committed IN (0,1)),
    payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS file_operation_scopes (
    operation_id TEXT NOT NULL REFERENCES file_operations(operation_id) ON DELETE CASCADE,
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    PRIMARY KEY (operation_id, host_dev, host_ino)
);
CREATE INDEX IF NOT EXISTS file_operation_inodes ON file_operation_scopes(host_dev,host_ino);
