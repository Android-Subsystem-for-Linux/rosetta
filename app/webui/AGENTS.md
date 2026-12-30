# app/webui 模块约定

本文件覆盖宿主原生管理界面 `app/webui/{go,kotlin,ts}/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 进程边界与安全隔离

- **独立 `:webui` `LifecycleService`（非 `EmployeeService`）**：归属 `app/`，由 `:main` `WebUiClient` 直接 `BIND_AUTO_CREATE | BIND_IMPORTANT` 绑定；**严禁**继承 `EmployeeService`、触碰 `framework/process/`、占用 512 槽位、写 `supervisor.db` 或依赖 `runtime/*`。
- `WebUiService.onCreate()` 显式调用 `Os.prctl(PR_SET_DUMPABLE, 1, 0, 0, 0)` 保障 Release 读 `/proc/self/auxv`；`WebUiControl` 仅暴露 `ensureStarted`、`mintLocalSession`、`getEngineStatus` 三方法。
- **随机回环端口与 Gate Cookie（不支持外部浏览器）**：Go 后端绑 `127.0.0.1:0` 并启动期生成 256-bit `rosetta_gate` Cookie；`e.Pre` 顶层中间件对一切未携有效 Cookie 请求（含 `/api/health`、静态资产）fail-closed 返回 `403`；仅 App 内 WebView 经 `mintLocalSession()` 注入会话，已移除固定 `3552` 端口与外部 `localhost` 入口。

## Go 后端、SQLite 与省电不变量

- **初始化顺序铁律**：打开 SQLite 前必须先设 `TMPDIR`/`SQLITE_TMPDIR`、环境变量并原子应用 `<dataDir>/.pending-restore/`；宿主生产代码零 `/app/data`、`/var/run/docker.sock` 与 `os.Getwd()` 依赖，对 Android SELinux `EACCES` 宽容降级。
- **SQLite 与 Francis 单机模式**：经 `//bindings/sqlite:sqlite_cgo`（SQLite 3.50.1，`bindings/sqlite/overlay.BUILD.bazel`）在 Android 动态链 `libsqliteJni.so`；DSN 集中强注 `_foreign_keys=1` + WAL（内存库因 `OMIT_SHARED_CACHE` 固定单连接）。Francis 走 `StandaloneSQLiteBacked` + `francis_sqlite3.patch`，在 `MaxHosts==1` 跳过 10 s 租约写盘与 UDP `3551` 监听（零 UDP 端口）。凭据由 `KeyStoreEnvelope` 加密存于 `files/webui-secrets.enc`。
- **静态资产与前端**：移出 `go:embed`——`//app/webui/ts:dist`（关 `precompress`）以 `ZIP_DEFLATED` 打包至 `assets/webui/`（改前端不重链 `libasl.webui.so`），`/__rosetta_fonts/*` 懒读 `AssetSlices.locateErofsSlice("fonts.erofs")`（零常驻 FD）；App 内 `DashboardBrowser` 本地拦截资产与字体，仅放行 `/api/*` 与 WS。`src/app.html` **必须在主题脚本前加载单源 `static/color-scheme-shim.js`**（防 Chromium 74–105 首帧闪烁），`theme_style_id` 统一为 `"webui-app-theme"`。
- **宿主壳与视口契约**：契约单源归 `contracts/proto/asl/dashboard/dashboard.proto`。`DashboardHostService` 经 `framework/grpcjsb` 提供 `WatchCommands`（推送 `ViewportUpdate`：安全区、`--rosetta-font-scale`、铰链变量、`posture` `flat`/`book`/`tabletop` 与 `ime_open`）、`ReportFrame`/`ReportScheme`/`ReportOverlay`、`SaveDownload`、`RefreshLocalSession`（401 单飞重签 Cookie，`:webui` 退出时转前台自愈并保留当前相对路径）、`ReadClipboard`/`WriteClipboard` 与 `OpenExternalUrl`（仅放行 `http`/`https`）。软键盘由原生 `MainFragment` 在非原生显示态消费 `Type.ime()` 并在动画结束时对 `webContainer` 一次性施加底部 padding 避让，`DashboardViewport` 按 `imeAnimationSource`/`imeAnimationTarget` 端点推送 `ime_open`（零 60fps 推送风暴）；`ime_open=true` 时 `--rosetta-inset-bottom` 置 `0px`、隐藏底栏且前端冻结 `IsMobile.#shortViewport`（防二次减高与平板/折叠屏布局翻转）。

## 保留与裁剪边界

- **保留**：本机单环境（`environmentId="0"`）容器/镜像/BuildKit/Compose/GitOps、Trivy（`docker.sock` 扫描）、Copacetic、Rustic/两阶段恢复、11 渠道出站通知、`metrics-sampler` 与 11 个 Francis 工作流；统一 `/settings` 5 分组设置（`/settings/docker` 整合本机内置 `dockerd` 状态/端口绑定/镜像加速与环境运行/拉取/定时清理，含 `toolsImageRegistry`，无独立 `/settings/engine`；`/agents/0` 保留本机环境详情与功能开关）；省电默认 `pollingEnabled=false`、`vulnerabilityThreatIntelEnabled=false`。
- **已裁剪（勿恢复）**：`pkg/system/gpu.go`、远程多节点反向隧道（`pkg/agent`/`enrollment`/`tunnel.proto`）、入站 Webhooks、`environment-health`/`docker-client-refresh`、PostgreSQL、Podman/Swarm、SelfUpgrader、LDAP/OIDC/Passkey、OpenTelemetry、`internal/appimages`（白标/PWA/Favicon）、`internal/apikey`、`internal/group`、多用户/角色管理与认证设置路由、`/login` 与 `/logout`、`/system` 与 `/account` 顶层入口（已统一并入 `/settings` 5 分组）。
- 保留上游 BSD-3-Clause [LICENSE.upstream](LICENSE.upstream)。
