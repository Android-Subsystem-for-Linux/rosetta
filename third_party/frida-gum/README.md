# third_party/frida-gum

frida-gum devkit —— 本项目**唯一第三方依赖**(红线 5 / INV-12)。

## 版本与来源

- 版本:**17.17.0**
- 来源:https://github.com/frida/frida/releases/tag/17.17.0
  (`frida-gum-devkit-17.17.0-android-<arch>.tar.xz`)
- 校验:原始归档留存于 `references/`(不进 git);更换版本时同步更新本文件。

## 目录

| 路径 | 内容 | 说明 |
|------|------|------|
| `android-arm64/frida-gum.h` | 全部公开 API 的合并头文件 | 见下方"已核对的 API 面" |
| `android-arm64/libfrida-gum.a` | 静态库(~77 MB,Git LFS 管理) | 链接参数见下 |
| `android-arm64/frida-gum-example.c` | 官方示例 | 编译命令见其文件头注释 |
| `macos-arm64/` | 同版 devkit 的 macOS 主机变体(~42 MB,LFS) | **仅用于 L1 主机侧单元测试**(开发机即 Apple Silicon);不进 APK、不进 Android 构建 |

v1 交付目标仅 **android-arm64**(技术方案 §1 架构范围);`macos-arm64` 是
L1 测试基建。x86_64 等其余架构的 devkit 归档在 `references/` 内,进入对应
阶段时再按同一布局补入。

## 链接参数(自官方示例)

```
-DANDROID -ffunction-sections -fdata-sections
-L<dir> -lfrida-gum -llog -ldl -lm -pthread
```

## 已核对的 API 面(v17.17.0,与技术方案引用一致)

- 初始化:`gum_init_embedded()` / `gum_deinit_embedded()`
- ELF:`gum_elf_module_new_from_file()`、`gum_elf_module_load()`、
  `gum_elf_module_get_entrypoint/preferred_address/mapped_size/interpreter()`、
  `gum_elf_module_enumerate_segments/sections/relocations/dynamic_entries/symbols()`
- 代码生成:`gum_arm64_writer_new()`、`put_b_imm()`、`put_br_reg*()`、
  `put_bl_imm()`、`put_ldr/str_*()`、`put_bytes()`、`flush()`、
  `gum_arm64_writer_can_branch_directly_between()`
- 内存:`gum_memory_allocate()`、`gum_memory_allocate_near()`
  (`GumAddressSpec{near_address, max_distance}`)、`gum_memory_release()`、
  `gum_mprotect()`、`gum_memory_patch_code()`(内部处理 W^X 翻转)、
  `gum_memory_mark_code()`、`gum_clear_cache()`、`gum_memory_scan()`
- 反汇编:Capstone 已内置(`cs_*` 符号经 `_frida_cs_*` 重映射,
  `CS_ARCH_ARM64` 可用)

**注意(经符号表与上游生成机制核实)**:`GumArm64Relocator`/`GumArm64Reader`
**符号存在于 .a 内**(14 + 3 个),但**不在 devkit 头文件公开面**——devkit
的 `frida-gum.h` 以 `gum/gum.h` 为伞头做 include 闭包生成,闭包只经
`gumstalker.h` 引入各架构 writer 头,relocator/reader 头从未进入
(16.7.5–17.17.0 一致)。它们是编译进库的内部类,符号随库分发但不在公开
契约上;**项目纪律:不得手写 extern 声明使用这些内部符号**(ADR-0007 已
否决)。v1 不需要它们:ARM64 svc→b 等长覆写无指令搬移;svc 识别走头文件
内公开的内置 Capstone。

## 许可证

frida-gum 采用 **wxWindows Library Licence 3.1**(允许静态链接闭源/其他
许可作品;devkit 以静态库形式发布即为此用途)。许可证文本:
https://github.com/frida/frida/blob/main/COPYING
风险登记 R8:法务确认后归档。
