# app/webui 模块约定

本文件覆盖宿主原生管理界面模块 `app/webui/`（`go/`、`kotlin/`、`ts/` 与 `LICENSE.upstream`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 架构与进程边界

- **应用层独立 `:webui` 进程（非 `EmployeeService`）**：`app/webui/kotlin/src/main/AndroidManifest.xml` 声明非导出 `WebUiService : LifecycleService()`（`android:process=":webui"`），由 `:main` 进程级单例 `WebUiClient` 直接以 `BIND_AUTO_CREATE | BIND_IMPORTANT` 绑定（与 `:supervisor` / `engine` 及空白 WebView 预热在 `Application.onCreate()` 并行启动）。
- **零侵入运行时框架**：本模块归属 `app/`，**严禁**继承 `EmployeeService`、修改 `framework/process/`、占用 512 虚拟槽位或写入 `supervisor.db`，且零依赖 `runtime/*`。
- **进程卫生**：`WebUiService.onCreate()` 显式调用 `Os.prctl(OsConstants.PR_SET_DUMPABLE, 1, 0, 0, 0)`，保障 Release 包下 Go 读取 `/proc/self/auxv`；`RosettaApplication` 在 `:webui` 进程跳过无关启动任务。
- **极简 Binder 接口（`WebUiControl`）**：仅暴露 3 个挂起方法（零新增 Parcel 类型）：
  - `ensureStarted(dockerSocketPath: String): Int`：进程内单飞幂等启动 Go HTTP 服务，返回 `127.0.0.1:0` 实际分配的随机回环端口；
  - `mintLocalSession(): List<String>`：内存直签 256-bit `rosetta_gate` Gate Cookie 与管理员会话 `Set-Cookie`（零密码校验、零 Argon2id、零 HTTP 登录往返）；
  - `getEngineStatus(): String`：复用 Go 已连接的 `mobyClient` 返回本机引擎状态 JSON。

## Go 后端（`app/webui/go/` → `libasl.webui.so`）

- 归属仓库根单 `go.mod`（importpath：`github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/...`），通过 `gobind_native_library` 编译为独立 `libasl.webui.so`（配置 `init_deps = ["//framework/foundation/go/logcat/stdioinit"]`，`proctitle.Set("rosetta-webui")`，`gobind` 端口类型用 `int32`）。
- **初始化顺序铁律**：在打开 SQLite 之前设置 `TMPDIR=<dataDir>/tmp` 与 `SQLITE_TMPDIR=<dataDir>/tmp`，并设 `HOME`、`XDG_CONFIG_HOME`、`XDG_CACHE_HOME`、`DOCKER_CONFIG`、`DOCKER_HOST` 与 `SSL_CERT_FILE` / 不存在的 `SSL_CERT_DIR`；在打开 SQLite 前原子应用 `<dataDir>/.pending-restore/`（原生两阶段恢复）。
- **全量路径与宿主指标适配**：`paths.go` 将宿主运行期路径锚定至 `<dataDir>`（宿主生产代码零 `/app/data`、`/var/run/docker.sock` 与 `os.Getwd()` 依赖：`pkg/vuln/trivy.go` 对空 `dockerHost` 显式报错，`pkg/projects/load.go` 缺省取 `paths.DefaultProjectsDir()` 并在为空时报错，`internal/config/schema/schema.go` 要求显式 `sourceRoot`）；`hoststats.go` 与 `internal/metrics`、`internal/system/children/host` 对 `/proc/*`、`/sys/class/*` 的 Android SELinux `EACCES` 宽容降级（内存优先走 `Host.MemoryInfo()`，磁盘直查 `unix.Statfs`）。
- **存储、Francis 单机省电与凭据**：本地使用 `mattn/go-sqlite3`（`-DUSE_LIBSQLITE3`）与 `gorm.io/driver/sqlite`，经 `//bindings/sqlite:sqlite_cgo` 在 Android 动态链接全 APK 唯一共享库 `libsqliteJni.so`（`androidx.sqlite:sqlite-bundled:2.7.1`，SQLite 3.50.1；`gobind_native_library` 声明 `extra_providers = ["//bindings/sqlite:libsqliteJni_so"]`，头文件来自 `//bazel/overlays/bench_sqlite.BUILD.bazel` 的 `:sqlite3_headers`），在非 Android 宿主 `go_test` 静态链接 `:sqlite3_host`。`pkg/sqlite/dsn.go` 剥离调用方传入的 `_foreign_keys`/`_fk` 覆写，由 `internal/database/database.go` 与 `pkg/francis/provider.go` 集中强制注入 `_foreign_keys=1`（同时统一 `_journal_mode=WAL`、`_busy_timeout=10000`、`_txlock=immediate`，拒绝旧 `_pragma` 参数；因 `OMIT_SHARED_CACHE`，内存库固定单连接）。Francis 演员引擎采用 `StandaloneSQLiteBacked`（工作集常驻内存 + 透写 SQLite），配合 `bazel/patches/francis_sqlite3.patch` 在 `MaxHosts == 1` 单机模式下跳过 `standaloneOwnerLease` 10s 写盘心跳与 `peerServer` UDP `3551` 监听（零 UDP 端口占用）。`webui.db` 以单一 `schema.sql` 初始化（保留 2 处必需 settings seed 与 `EnsureBuiltInRoles`）；`WebUiCredentials` 使用 `KeyStoreEnvelope` 将 `encryptionKey` 与 `adminPassword` 静态加密存于 `files/webui-secrets.enc`（仅 `:webui` 进程读写，零明文临时 `_FILE`，排除备份）。
- **随机回环端口与 Gate Cookie 隔离（不支持外部浏览器）**：Go 后端直接绑定随机端口 `127.0.0.1:0`，启动期经 `crypto/rand` 生成 256-bit `rosetta_gate` Cookie 令牌；`e.Pre` 顶层中间件对一切未携带有效 Gate Cookie 的请求（含 `/api/health`、`/api/openapi.*`、登录页与静态资产）一律 fail-closed 返回 `403 Forbidden`。App 内 WebView 通过同 UID Binder `mintLocalSession()` 获取 Gate Cookie 与管理员会话 Cookie 写入 `CookieManager`，CORS/CSRF/WebSocket Origin 仅白名单精确 `http://127.0.0.1:<port>`，不再暴露固定 `3552` 端口或 `localhost` 外部浏览器入口。
- **静态资产与字体回退（`staticfs.go`）**：前端彻底移出 `go:embed`。Go 侧懒开 `base.apk`（`archive/zip`）从 `assets/webui/` 服务非 `/api/*` 路由（`_app/*` 缺失返回 404，其余 SPA 回落 `index.html`），并由 `WebUiService` 经 `AssetSlices.locateErofsSlice(app, "fonts.erofs")` 传入 `(fontsPath, fontsOffset, fontsLength)`，按请求懒开 `os.Open(fontsPath)` + `io.NewSectionReader` + `github.com/erofs/go-erofs` 直接服务 `/__rosetta_fonts/*`（兼容 Fat APK、AAB 分包与回退缓存，零空闲常驻 FD）。

## SvelteKit 前端（`app/webui/ts/` → `assets/webui/`）

- 纳入根 `pnpm-workspace.yaml` 与 `pnpm-lock.yaml`，直接消费根 `@npm`、`//framework/grpcjsb/ts:client_srcs` 与 `//contracts/proto:dashboard*_ts`。
- 合并原仪表盘壳脚本至 `src/lib/rosetta/{bridge.ts,shell.ts,shell.test.ts}`；`shell.ts` 按 `document.readyState` 初始化并用 `isGrpcJsbAvailable()` 门控，在外部浏览器安全空转。
- `vite.config.ts` 关闭 `precompress`（APK 自带 DEFLATE 压缩）；构建目标 `//app/webui/ts:dist` 经 `compressed_asset_dirs`（`ZIP_DEFLATED`）打包至 `assets/webui/`，修改前端不重链 `libasl.webui.so`。
- `src/app.html` 在主题脚本前加载单源 `static/color-scheme-shim.js`（`%sveltekit.assets%/color-scheme-shim.js`，Chromium 74–105 零首帧闪烁），`src/lib/rosetta/shell.ts` 仅读取 `window.__rosettaSetSystemDark`（缺失时返回空操作函数，不保留重复实现）；`src/routes/layout.css` 通过 `/__rosetta_fonts/` 声明 `HarmonyOS Sans SC` 与 `JetBrains Mono` `@font-face`；`theme_style_id` 统一为 `"webui-app-theme"`。
- App 内 `DashboardBrowser` 经 `shouldInterceptRequest` 直接本地拦截 `assets/webui/*` 与 `/__rosetta_fonts/*`，仅放行 `/api/*` 与 WebSocket 到 `127.0.0.1:<port>`，并向 `AndroidWebViewGrpcJsbBridge` 注入本地资产 `documentFetcher` 兼容 WebView 74–105。

## 功能保留与裁剪边界

- **保留**：本机单环境（`environmentId="0"`）容器/镜像/BuildKit/Registry/卷/网络/端口全套、Compose Projects（宿主 `projectPath` 直 `TypeBind` 与本机归档导出/导入）、GitOps（`go-git`）、Trivy（`docker.sock` 扫描）、Copacetic、Rustic+S3/卷备份、原生两阶段系统备份恢复、用户容器更新器、Events/Activity/Quick Search/Diagnostics、11 渠道出站通知、实时监控与历史指标（`metrics-sampler` 保持原样）、本地管理员认证与 `pkg/authz`、全部 11 个 Francis 工作流与定时任务。省电默认：`pollingEnabled = false`、`vulnerabilityThreatIntelEnabled = false`（手动触发与打开开关照常可用）。
- **裁剪**：PostgreSQL 分支与 50 条历史迁移、无引用的 `auth_transactions` / `environment_update_jobs` 表、Podman/systemd/quadlet/D-Bus（含路由/权限/`workspace-files.ts` 语言映射）、Docker Swarm 路由/设置/权限与死分支、桌面 Linux GPU 监控（`pkg/system/gpu.go`、`GpuMonitoringEnabled`/`GpuType`）、远程多节点 Agent 反向隧道与 Enrollment（`pkg/agent`、`internal/enrollment`、`contracts/proto/asl/webui/tunnel.proto`、h2c `grpc.Server`、`yamux`、`go-proxyproto`、跨节点 `project/transfer`、`/agents` 隧道 UI）、入站 Webhooks（`internal/webhook`、`/api/webhooks/trigger/{token}` 与前端 Webhook UI）、单机无意义的 `environment-health` 与 `docker-client-refresh` 后台定时任务、自容器自省与自升级（`kit.getarcane.app/sys/cgroup`、`PUID`/`PGID`、`SelfUpgrader`）、CLI/TUI/Playwright/Scalar（`/api/docs`）、APNs、OpenTelemetry、LDAP/OIDC/Passkey/WebAuthn 设置/类型/死分支、`precompress`、`MonaSans`、`paneforge` 与 `fallow`。
- **外部坐标与待替换资产**：保留真实外部镜像拉取坐标（如 `getarcaneapp/trivy-*`）；`app/webui/go/resources/images/` 中仍含上游图标资源（待基于 `app/artwork/` 单独重绘替换）。

## 命名、许可证与第三方依赖

- 全部第一方目录、包名、目标名、数据库文件名、样式 ID 与文档统一使用 `webui` / `WebUI` 命名（进程显示名 `rosetta-webui`，字体路由 `/__rosetta_fonts/`）。
- 保留上游 BSD 3-Clause 版权声明 [LICENSE.upstream](LICENSE.upstream)（`Copyright (c) 2025, Kyle Mendell`），打包至 `assets/licenses/app/webui-upstream-BSD-3-Clause.txt`。
- 根 `go.mod` 中保留的 `kit.getarcane.app/*`（已移除 `kit.getarcane.app/sys/cgroup`）与 `getarcane.dev/copacetic` 作为普通外部第三方 Go 依赖引用，不作 fork 维护。
