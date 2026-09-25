# binfmt_misc 扩展

gVisor fork 只添加装载器与 Kernel 的扩展接口，并在 procfs 放置可挂载的 `/proc/sys/fs/binfmt_misc` 空目录；两项改动与 mmap、xattr 补丁分别提交。每个 Kernel 可在启动前安装一个二进制格式处理器；解释器匹配、注册表及 `binfmt_misc` 文件系统都位于 `core/pkg/sentry/extensions/binfmt`。不同 Kernel 的注册规则互不影响。

装载器向处理器提供 256 字节的文件头、路径、参数和可执行文件引用。匹配结果给出解释器路径、新参数及 `P/O/C/F` 选项。`F` 在注册时打开并持有解释器；`O` 在 exec 提交时把原可执行文件装入新进程的 FD 表，并填写 `AT_EXECFD`；`C` 使用原文件计算执行凭证。格式重定向沿用装载器原有的遍历次数限制。

文件系统公开 `register`、`status` 和每条规则的管理文件。规则 ID 只在扩展内部用于区分同名规则被删除后重新注册的情况，不是跨进程协议。安装入口是 `binfmt.Install`，须在 Kernel 启动前调用。

目前解析、匹配、隔离和参数改写测试在 arm64 模拟器通过；Android 内核 Stage 测试已在 `/proc/sys/fs/binfmt_misc` 挂载树外文件系统。`F/O/C` 的完整 exec 测试和正式容器启动接线仍待完成。
