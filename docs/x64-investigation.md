# x64(box64)启动崩溃调查与根因修复

2026-09-29。调查对象:官方成品 box64(Debian 0.4.3、pi-apps 0.4.5,均为固定镜像基址 EXEC)在 rosetta 栈里启动即崩(`SIGSEGV`,自构建 `NOLOADADDR=ON+PIE` 版却能跑)。

## 根因(已确认并可复现)

**Frida Gum 在 arm64-linux 上没有任何 CPU 特性探测**:`gum/gum.c` 的 `gum_do_query_cpu_features` 对 arm64-linux 落入 `#else` 直接 `return 0`,因此 `GUM_CPU_PTRAUTH` 永不被置位。

后果链:
1. Gum 在间接跳转(寄存器目标,`br`/`ret`/`blr`)的块分派前,**仅当** `cpu_features & GUM_CPU_PTRAUTH` 才发 `xpaci`(剥离指针签名)。PTRAUTH 不置位 → `xpaci` 全跳。
2. 全量 PAC(指针认证)构建的二进制,其间接跳转目标带 PAC 签名(顶字节,如 `0x2000…`)。
3. Gum 拿**带签名的地址**去查翻译块——查不到(块注册在未签名地址)。
4. 于是直接取指落在带签名的非规范地址上,`SIGSEGV` 死亡。

数字佐证(高度相关的二分):
| 二进制 | PAC 指令数 | 结果 |
| --- | --- | --- |
| 官方 box64 0.4.3(Debian) | **145,451** | 崩 |
| Debian glibc 2.44 的 ld.so | **504** | 崩(连普通 arm64 hello 都崩) |
| pi-apps box64 0.4.5 | EXEC(PAC 构建) | 崩 |
| 自构建 box64(`NOLOADADDR=ON+PIE`) | **3** | 能跑 |
| Ubuntu glibc 2.39 ld.so | **2** | 能跑 |
| Ubuntu glibc 2.35 ld.so(rootfs) | **0** | 能跑 |

崩溃现场(与机制完全吻合):客体取指落在一个把有效代码页地址(`0x3cb4582588`,疑为 box64 dynarec 生成区)与 `0x20` 顶字节签名拼成的地址 `0x20003cb4582588` 上,即 PAC 签名未被剥离的形态。

## 修复(已落地)

`third_party/frida-gum` 提交 `c8fad96`:在 arm64-linux 的 `gum_do_query_cpu_features` 里按 `/proc/cpuinfo` Features 的 `paca`/`pacg` 探测并置位 `GUM_CPU_PTRAUTH`(此前该函数对 arm64-linux 直接返回 0)。这恢复了 Gum 既有的 `xpaci` 剥离逻辑。改动仅 arm64-linux 生效,不动其他平台。

**验证(设备实测):**
- 官方 Debian box64 0.4.3:`--version` 正常打印(`Box64 arm64 v0.4.3`)。
- box64 执行 x86_64 静态 hello:输出 `hello x64 via box64`,exit=42(两次一致)。
- glibc 2.44 的 arm64 hello(此前同 PAC 根因也崩):正常输出。
- arm64 基线路径无性能回退:socket_abstract 中位子项仍 **13ms**(与修复前一致)。

## 排除过的假设(全部 A/B 实测)

- **O4 run 摊销**:硬关(FORCE=1)后 box64 照样崩 — 无关。
- **glibc 版本**:box64 在 2.39/2.44 下都崩 — 不是 glibc 特有(但 glibc 2.44 的 ld.so 单独也崩,是同一 PAC 根因)。
- **`/proc/self/maps` 伪造 `[vsyscall]` 行**(arm64 不该有,x86_64 惯例):已修(独立 gVisor 补丁),但修后 box64 仍崩 — 必要非充分。
- **HWCAP=0**:`cpuid.Initialize` 补上并不能救——后查明该调用在 android 构建下本就是空操作,从来没生效过(见末节);崩溃根因是 PAC。

## 附带发现(x64 后续要处理的坑)

- **暴露真实 HWCAP 的代价(已证伪)**:`cpuid.Initialize` 曾被指引发 TCP 类测试 20 倍回退并因此移出主线。复查证伪:该调用在 GOOS=android 构建下是**完全空操作**(上游 cpuid 的 `initCPUInfo`/`initHWCap` 均 `runtime.GOOS != "linux"` 早退,设备日志确认 `readHwCap only supported on linux, not android`),它从未向客体暴露过任何特性位,不可能构成因果。当时的回退真因是设备状态降级(基线后段 socket/tcp 字母区,与既有记录模式一致)。**结论:android 路径客体 HWCAP 恒为零是结构状态;要暴露 HWCAP 需先把 cpuid 的 auxv 初始化移植到 android(getauxval 或放开 /proc/self/auxv 门禁并验证 SELinux 允许应用读自身 auxv),这是独立的产品决定。**
- box64 仍要求 glibc≥2.39(Debian 版);glibc 2.39/2.44 在 PAC 修复后均可工作。
- box64 的 dynarec 生成代码页与我们代码注册/失效路径的兼容性,尚未单独压力验证。

## 现状与下一步

x64 机制已按本调查结论重建于 main(2026-09-29):官方成品 box64 0.4.3-3+dfsg-1 + glibc 2.44-2 闭包,go:embed → tmpfs → binfmt 系统后备规则转发,设备端到端验证通过(x86_64 hello 直接执行 exit=42)。落地中新增的教训:**patchelf 改长 interpreter/rpath 会做页移重排,产生 vaddr 交叠的 PT_LOAD,gVisor 按 vaddr+memsz 顺序校验拒载(Linux 容忍);解法是 interpreter 原地改为短别名 `/usr/lib/x64loader/ld`(缩短替换不动段布局),别名由 boot 建符号链接,glibc 搜索路径经 binfmt 环境项注入。** 后续:动态链接 x64 负载与 dynarec 缓存压测。**HWCAP 暴露已于 2026-09-29 完成**(gVisor cpuid 移植 android `1e17139` + sentry 恢复 `cpuid.Initialize` `4ca9368`),客体 Features 位呈现,arm64 基线冒烟与 x64 链路均无回退。
