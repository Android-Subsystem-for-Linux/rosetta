# 仓库协作约定

- 只服务单个类的实现逻辑放在该类内部；不单拆文件，不写非工具性质的顶层函数。

- 优先构建和验证 arm64;客体指令经纯 Rust DBT 翻译,在 AMS 管理的 Worker Service 原生线程执行。x64 须取得用户明确授权。
- `core` 负责 Go 与 gVisor 接入，`workers` 负责 Android Service 进程，`a64shim` 负责直接原生交互。
- `a64shim` 的外部声明由 bindgen 生成,宿主对象接口由 UniFFI/gomobile 生成。Binder 传代理引用,不传原生堆指针。
- `isa`/`translate` 禁止 unsafe;原生效果集中在 `arena::mem`、`abi::shm`、`runtime::{asm,signal,sys}`。`a64dbt` 只读参考,须独立核对正确性。
- gVisor 接入补丁保持最小，并分别提交；`binfmt` 与 `xattr` 的具体实现放在 gVisor 树外。
- 在 AMS 创建的进程中由 a64shim 复刻原版 systrap 的执行环境，让 sentry 尽量沿用原版代码，bug 优先隔离在 a64shim。DBT 缓存一致性由执行端承担；不添加内核通知、systrap 写入协调或替代协议。考虑任何内核或 systrap 功能扩展前，必须先认真核对能否在用户态实现；若仍认为必要，先向用户提交具体依据与方案，取得明确授权后才能修改。不得以“可选接口”“树外协调”或重命名绕过此边界。
- 沿用上游 systrap 的消息与寄存器布局，不自建替代协议。
- Supervisor 是唯一产品 FGS。组件选择仅在 Kotlin;Go/Rust 不理解 Android 进程槽位。sentry 持有到子 worker 的重要绑定。
- 本次整体重构期间允许针对性探针试验与编译检查，不运行完整 baseline；完成后统一执行、差分、性能和 baseline 验证。验收 ≥229/255 且逐项零回退。（用户于 2026-10-02 明确放开探针运行。）
- 未经明确要求，不发布或推送第三方分支。
