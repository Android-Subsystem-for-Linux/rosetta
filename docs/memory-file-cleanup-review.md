# 普通文件 MemoryFile · 异常残留处理

[目标总稿](target-review.md) · [内存文件](memory-files.md) · [一次性探测](startup-memory.md)

**已批准：优先 O_TMPFILE；不支持时，创建和清理共用短时跨进程锁。保持原 MemoryFile 后端选择和数据路径。**

```mermaid
flowchart TB
    File["已选普通文件后端"] --> Anonymous["O_TMPFILE / RW / CLOEXEC / EXCL"]
    Anonymous -->|成功| FD["匿名普通文件 FD，nlink=0"]
    Anonymous -->|明确不支持| Lock["同一 flock 排他锁"]
    Anonymous -->|权限 / 空间 / I/O 错误| Error["返回实际错误"]
    Lock --> Sweep["清理本功能的有名残留"]
    Sweep --> Create["创建 / 取得 FD / unlink"]
    Create -->|成功| Unlock["释放锁"]
    Create -->|失败| Fail["关闭 FD，返回错误<br/>不扩容、不交付"]
    Fail --> Release["释放锁"]
    Unlock --> FD
    FD --> Use["原 ftruncate / mmap / futex / pgalloc"]
```

## 已核实

| 项目 | 结论 |
|---|---|
| 两处窗口 | Go backingFile 的 CreateTemp→Remove；HostPlatform 的 createTempFile→PFD.open→delete。SIGKILL 不执行 finally |
| 残留大小 | 两处均先 unlink 再扩容/写标记；通常只留下空文件、目录项和 inode；不能当作永远无残留 |
| API26 实测 | Linux3.18.94+、ext4：O_TMPFILE 创建成功，nlink=0、mode0600；Binder/SCM_RIGHTS 到 isolated 的共享写回、扩容/缩容、fallocate 分配、1000 次 futex 往返通过；打洞仍返回 EOPNOTSUPP |
| 旧 libc 细节 | Android8.0 的 open/openat 只在 O_CREAT 时读取 mode，O_TMPFILE 创建成 mode0000；原始 openat 正确，open后fchmod0600也已定点验证。Android9 源码已识别 O_TMPFILE |
| 设备覆盖 | 上述成绩仅证明这台 API26/ext4；设备内核、文件系统与策略不同，不能按 SDK 保证支持 |

[Linux O_TMPFILE 语义](https://man7.org/linux/man-pages/man2/open.2.html) · [Android8 open.cpp](https://github.com/aosp-mirror/platform_bionic/blob/android-8.0.0_r1/libc/bionic/open.cpp) · [Android9 open.cpp](https://github.com/aosp-mirror/platform_bionic/blob/android-9.0.0_r1/libc/bionic/open.cpp)

本产品 targetSdk 为36；API29+ 的 PFD.dup 使用 F_DUPFD_CLOEXEC，旧系统的 dup 则清除该标志，因此旧系统直接 libc.open + adoptFd。[Android10 PFD 源码](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-10.0.0_r1/core/java/android/os/ParcelFileDescriptor.java)

仅把 EOPNOTSUPP、已核对合法参数后的 EINVAL，以及确认目标目录存在时旧内核的 EISDIR/ENOENT 判为不支持；权限、空间或 I/O 错误直接返回。每次创建按实际结果选择，不增加平台能力枚举或探测服务。

## 创建和清理的并发规则

```mermaid
sequenceDiagram
    participant A as Sentry A / Go
    participant L as 共同 flock 锁文件
    participant B as Sentry B / Go
    participant S as Supervisor / Kotlin
    A->>L: LOCK_EX
    A->>A: 清有名残留；CreateTemp→unlink
    B->>L: LOCK_EX，等待
    S->>L: 启动清理 LOCK_EX，等待
    A->>L: unlink成功后释放；SIGKILL也释放
    B->>B: 取得锁后再清理/创建
    Note over A,S: 不持锁扩容、写数据、传FD、执行guest
```

| 范围 | 目标规则 |
|---|---|
| 临时文件位置 | 保留 Go 的 cacheDir/memory；probe 的当前 cacheDir。只识别 .rosetta-sentry-memory-*、.systrap-memory-*、shared-probe-*.tmp；不泛扫其他缓存 |
| 锁文件 | 与 rosetta.db 同一可信应用目录的 memory-file.lock；仅用于 flock，不入 SQLite、不传给 Sandbox；清理器永不删除/替换它，避免锁 inode 被换掉 |
| 获取方式 | 每次操作独立 open 锁 FD，CLOEXEC；Go 使用 unix.Open/Flock。Kotlin 优先公开 SDK：API29+ 的 Os.open/PFD.dup；旧系统通过已有 JNA/libc open + adoptFd 原子取得 FD。flock/unlink 使用 JNA，不反射隐藏 API，不把 JVM FileLock 的 fcntl 锁与 flock 混用 |
| 时机 | Supervisor 开始恢复前扫描一次；有候选文件才获取锁并重新扫描、清理。每次有名降级创建在同一锁内先清理，再创建并 unlink |
| SIGKILL | 锁 FD 最后引用关闭，等待者可继续；留下的命名文件在下一次清理中删除 |
| unlink失败 | 关闭未交付 FD，返回错误；残留可被后续清理。清理失败明确记录并拒绝继续有名创建，不不断积累新文件 |
| 性能 | 锁只覆盖低频目录/创建/unlink；O_TMPFILE 正常创建和 guest I/O 不加锁，不新增 Binder/Room 调用或后台轮询。旧系统 Kotlin 首次普通文件 probe、或各版本首次残留清理会加载现有 JNA；无残留时启动只扫描目录。Go 原始 openat 不受旧 libc mode 问题影响 |

创建锁 FD 不交付给其他进程，不复制为长期引用；持锁创建者死亡后等待者可继续。[flock 的 FD 生命周期](https://man7.org/linux/man-pages/man2/flock.2.html)

## 修改面与验收

| 位置 | 限定实现范围 |
|---|---|
| host.go / Host.backingFile | 普通文件分支优先 unix.Open(O_TMPFILE)；明确不支持才有名创建；保持现有 MemoryFile 参数与后端选择 |
| HostPlatform / MemoryFiles | 公开 SDK 优先；旧版本缺少合适接口才 JNA。FD 保持 CLOEXEC，再 Os.fchmod0600，避开旧 libc mode问题；不支持才进入有名创建与同一锁。缺失常量核对 NDK arm64 头文件；不加载 Go/Rust |
| Supervisor 启动 | Kotlin 清理本功能命名残留；在任何新 probe/执行负载前完成，存活 Sentry 的创建由同一锁保护 |
| 共享规则 | 共同目录/锁名/识别范围集中定义；无新服务、无 Lease、无进程登记或内存协议 |
| 验收 | O_TMPFILE支持/不支持、SIGKILL三个窗口、unlink失败、Supervisor更替时有存活Sentry、并发创建/清理、FD交付后独立存活、最终引用释放 |

**回收描述：**清理器只能 unlink 有名字的残留。成功 unlink/O_TMPFILE 的页缓存与磁盘块，由内核在最后一个 FD和映射释放后回收；关闭界面或只重启 Supervisor 时，其他持有进程可能继续存活，不能承诺“重启 App 全部清理”。不支持打洞的旧内核限制仍保留。

本项不改变 memfd探测、pgalloc、共享区布局、ASharedMemory缓存、资源载荷来源或生命周期；不增加旧 assets 目录迁移/扫描/启动清理。
