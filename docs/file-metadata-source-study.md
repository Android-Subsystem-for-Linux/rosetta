# 外挂元数据 · inode 生命周期源码依据

[总 review 的 N2](target-review.md) · [生命周期目标](file-metadata-lifecycle.md)

**这里是调研依据；用户已明确选择对齐 Samba/fakeroot 的外挂元数据水平，具体目标见总 review，不新增超越它们的外部变化识别机制。源码显示：DB/旁文件后端通常靠自己观察到的创建、删除、重命名更新记录；它们未普遍完整解决所有绕行操作。**

| 实现 | 关联与清理 | 对外部删除重建的边界 |
|---|---|---|
| Samba xattr_tdb | 默认 file ID 为 dev/ino；TDB key 只编码这两项。O_CREAT\|O_EXCL 成功与 mkdir 成功后清该 ID 的旧属性；目录删除或最后 link 删除成功后清记录 | getter Fstat 后直接按 key 查库，没有 generation/btime 的通用验证；两边都绕过 Samba 的删除/创建不会触发这些钩子，这是源码推导的限制 |
| Samba acl_tdb | NT ACL 存独立 DB，16字节 dev/ino key；有 unlink 清理。共同 ACL 读取路径可比对实际 ACL 的哈希，部分配置不做比对 | ACL hash 用于实际 ACL 一致性，不是 inode 代际唯一标识；不能将它视为所有复用都被识别 |
| Samba acl_xattr | security.NTACL 直接附在真实 inode 上 | 删除 inode 时属性随 inode 消亡，新 inode 不会仅因编号复用拿到旧属性；这依赖真实宿主 xattr，不符合本项目不写宿主属性的目标 |
| 原版 PRoot fake_id0 | stat 将当前宿主用户对应成伪 UID/GID；不提供本项目这种完整持久 DB 元数据 | 没有相同的独立 DB 旧 row 问题，不能据此认为它解决了 DB inode 复用 |
| Termux PRoot 的 USERLAND 分支 | 路径旁 .proot-meta-file.<文件名> 保存 mode/uid/gid；观察到 rename/unlink 时处理旁文件 | 外部删除原文件若留下旁文件，同路径的新文件仍可能读到旧记录；路径并不自动解决对应关系。此功能有 USERLAND 编译条件，不等同默认 PRoot |
| fakeroot 1.37.1.1 | faked 按 dev/ino 查模拟属性；libfakeroot 拦截 unlink/rmdir/rename 并通知 faked，最后 link 删除时移除记录 | 当前源码注释直接说明：删除未被捕获时，新文件复用 inode 就会读到旧 owner |
| Yocto Pseudo | DB 模拟文件属性，并记录路径；对检测到的 path mismatch 采用 abort | 官方记载环境外删除导致 inode 复用和旧 mode 污染；不是无条件完美检测，未声称同路径重建也必能发现 |

```mermaid
flowchart LR
    DB["独立 DB / 旁文件"] --> Hooks["观察到创建 / 删除 / rename"]
    Hooks --> Update["重置 / 清理 / 更新记录"]
    Outside["绕过该工具的操作"] --> Gap["钩子无法自然观察"]
    Native["真实 inode xattr"] --> Kernel["随 inode 自然生死"]
```

可借鉴的是明确创建后重置元数据、hardlink 生命周期、删除/覆盖回调及服务的管理边界。PRoot 的路径旁文件不能直接满足本项目的 hardlink/挂载别名一致性；Pseudo 的构建进程 abort 也不应不经 review 原样搬进长期运行的容器。

源码固定点：

- [Samba xattr_tdb 创建与删除钩子](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_xattr_tdb.c)、[TDB dev/ino key](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/lib/xattr_tdb.c)、[默认 file ID](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_default.c)。
- [Samba ACL TDB](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_acl_tdb.c)、[ACL 核验路径](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_acl_common.c)、[原生 xattr 后端](https://www.samba.org/samba/docs/current/man-html/vfs_acl_xattr.8.html)。
- [PRoot 上游 fake_id0](https://github.com/proot-me/proot/blob/25dc6a3134891f98a79f57ce1c2c1b23ff15cad1/src/extension/fake_id0/fake_id0.c)、[Termux 路径旁文件](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/fake_id0/helper_functions.c)、[unlink](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/fake_id0/unlink.c)。
- [fakeroot 1.37.1.1 删除通知源码](https://sources.debian.org/src/fakeroot/1.37.1.1-1/libfakeroot.c/)，实际读取 Debian 原始 tarball，固定版本与 SHA256 在调研产物中。
- [Pseudo 官方说明](https://wiki.yoctoproject.org/wiki/Pseudo_Abort)，官方源码站返回403，本项依据官方文档而非宣称已运行源码验证。

本轮只读源码/官方资料，无运行实验、产品实现或 baseline。完整下载来源与指纹存 .tools/audits/metadata-inode-20261008/source-audit.json，不引入产品依赖。
