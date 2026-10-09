# openat2 宿主兼容

[统一框架](host-compatibility-framework.md) · [兼容语义](host-compatibility.md) · [目标方案](target-review.md)

**Openat2 接入 gVisor 树内的统一 hostcompat 框架，与 Statx 共用平台许可与回退规则。Gofer 只替换一个调用前缀；Android/Linux 共用限定参数的旧接口实现。按统一框架完成定点验证后再运行最终 baseline。**

## 为什么上游与 API 26 表现不同

上游 [a7402ea](https://github.com/google/gvisor/commit/a7402ea5de253311ea085d054fc8540eb26af4be) 同时将父目录查询从 `open` 改为 `openat2`、允许 Gofer 自己的过滤器调用它，并将最低宿主 Linux 版本从4.14.77提高到 **5.6**。目的是禁止路径中的符号链接将操作导向其他位置；这个调用直接来自上游。

本项目的 API26 模拟器内核是 **3.18.94**，不满足这项要求。[openat2 从 Linux5.6 才提供](https://man7.org/linux/man-pages/man2/openat2.2.html)；[Android8 起所有 App 又都继承系统 seccomp](https://source.android.com/docs/security/app-sandbox)，普通 Worker 也一样。

```mermaid
flowchart TB
    Call["Gofer：宿主 openat2"] --> Env{"宿主环境"}
    Env -->|"上游支持的 Linux"| Allow["gVisor 自己的过滤器允许"]
    Allow --> Kernel["Linux ≥5.6 实现 openat2"]
    Kernel --> Result["FD / errno"]
    Env -->|"API26 App / 普通 Worker"| Android["Android 原过滤器拒绝"]
    Android --> Trap["SIGSYS / Gofer 死亡<br/>来不及返回 ENOSYS"]
```

API26 tombstone 显示 `SYS_SECCOMP`，ARM64 x8为437（openat2），对应 `fsgofer.getParentFD`。因此不能调用后再回退，也不能靠新加允许规则放宽已有过滤器。这与 executor 新增过滤、LISAFS 或虚拟元数据无关。上游在不满足要求的旧宿主上也没有这一调用的兼容保证。

## 树内设计

```mermaid
flowchart TB
    subgraph G["third_party/gvisor：统一兼容边界"]
        Gofer["fsgofer.getParentFD<br/>保留参数与调用者"] --> Wrap["hostcompat.Openat2"]
        Wrap --> Permit{"包内平台许可"}
        Permit -->|"允许"| Original["原 unix.Openat2"]
        Permit -->|"Android 禁止"| Walk["逐段 openat / O_NOFOLLOW"]
        Original -->|"ENOSYS"| Walk
        Original -->|"其他结果"| FD["FD / errno"]
        Walk --> FD
    end
```

`hostcompat.Openat2` 签名沿用 `unix.Openat2`，仅包装宿主调用；不新增产品接口、资源抽象或目录框架。Kotlin、core、a64shim 不接收版本标志，不增加兼容实现。

| gVisor 树内位置 | 目标修改 |
|---|---|
| `pkg/hostcompat` | 同名 `Openat2` 包装、私有平台许可和遍历实现集中于此；只兼容现有 Gofer 的 `O_PATH \| O_NOFOLLOW \| O_CLOEXEC`、`mode=0`、`RESOLVE_NO_SYMLINKS` 组合。允许原调用的平台先用原接口；ENOSYS 时共用回退，不忽略其他安全标志 |
| `runsc/fsgofer/lisafs.go` | `getParentFD` 的一处 `unix.Openat2` 改用树内包装；硬链接、socket chmod、symlink 时间修改仍调用原函数 |

许可与内核能力分开处理：Android 目标先采用允许的旧调用组合，不凭 API26 的结果猜测新系统，也不凭内核≥5.6推断 Android 允许。不设置未经源码核实的 SDK 阈值；新系统恢复原调用须先证明平台许可。API36 guest 返回权限错误，不能单独证明已执行 openat2。

## 语义、成本与验收

```mermaid
flowchart LR
    Start["起点目录 FD"] --> Next["以当前 FD 打开下一段<br/>openat / O_PATH / O_NOFOLLOW"]
    Next --> Middle{"中间段？"}
    Middle -->|"是"| Check["验证目录 / 拒绝符号链接<br/>关闭前一段 FD"]
    Check --> Next
    Middle -->|"否"| End["保留末段 O_PATH / O_NOFOLLOW 语义<br/>返回 FD"]
```

逐段使用已经打开的 FD；不先检查路径再重新打开，错误关闭临时 FD。末段 `O_PATH | O_NOFOLLOW` 可取得符号链接本身的 FD，保留这项原语义，不强行换成另一种目录 API。保留不跟随中间符号链接的约束，不承诺用户态遍历与单次内核解析在所有并发情形下完全等价。

兼容成本随路径深度增长：逐段 openat、必要的属性检查与 close。仅影响上述三类父目录查询，不增加普通 read/write/stat、SQL、RPC 或缓存访问的开销；Linux 支持时保留单次原调用，不支持时使用同一限定回退。单次 `open` 的 `O_NOFOLLOW` 只限制末段，不能保留上游的中间路径约束。

批准后的顺序：统一框架接入与参数/路径/FD 测试 → API26/36 真实 Worker 三类操作及路径深度耗时 → qualityCheck → 单独 gVisor 提交 → 冻结产物、复验回退和 baseline。覆盖中间/末段符号链接、缺失路径、非目录、目录改名竞争与 FD 不增长；保留宿主权限/SELinux 错误，不做 COW 或 SIGSYS 模拟。

LISAFS 消息/布局/编解码、systrap、memfd、assets 供给与缓存协议保持既有契约。
