-- rosetta.db 中由同源 HostFS 写入的表；属性按真实 inode 共享。
-- Supervisor(Room 建库回调)与 HostFS(Go 文件后端)都执行这份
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
CREATE TABLE IF NOT EXISTS file_link_counts (
    object_id TEXT NOT NULL PRIMARY KEY,
    root_key TEXT NOT NULL,
    host_dev INTEGER NOT NULL,
    host_ino INTEGER NOT NULL,
    link_count INTEGER NOT NULL CHECK (link_count > 0),
    UNIQUE (host_dev, host_ino)
);
