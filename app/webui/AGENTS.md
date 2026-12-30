# app/webui 模块约定

本文件覆盖宿主原生管理界面 `app/webui/{go,kotlin,ts}/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 进程边界与安全隔离

- **独立 `:webui` `LifecycleService`（非 `EmployeeService`）**：归属 `app/`，由 `:main` `WebUiClient` 直接 `BIND_AUTO_CREATE | BIND_IMPORTANT` 绑定；**严禁**继承 `EmployeeService`、触碰 `framework/process/`、占用 512 槽位、写 `supervisor.db` 或依赖 `runtime/*`。
- `WebUiService.onCreate()` 显式调用 `Os.prctl(PR_SET_DUMPABLE, 1, 0, 0, 0)` 保障 Release 读 `/proc/self/auxv`；`WebUiControl` 仅暴露 `ensureStarted`、`mintLocalSession`、`getEngineStatus` 三方法。
- **随机回环端口与 Gate Cookie（不支持外部浏览器）**：Go 后端绑 `127.0.0.1:0` 并启动期生成 256-bit `rosetta_gate` Cookie；`e.Pre` 顶层中间件对一切未携有效 Cookie 请求（含 `/api/health`、`/login`、静态资产）fail-closed 返回 `403`；仅 App 内 WebView 经 `mintLocalSession()` 注入会话，已移除固定 `3552` 端口与外部 `localhost` 入口。

## Go 后端、SQLite 与省电不变量

- **初始化顺序铁律**：打开 SQLite 前必须先设 `TMPDIR`/`SQLITE_TMPDIR`、环境变量并原子应用 `<dataDir>/.pending-restore/`；宿主生产代码零 `/app/data`、`/var/run/docker.sock` 与 `os.Getwd()` 依赖，对 Android SELinux `EACCES` 宽容降级。
- **SQLite 与 Francis 单机模式**：经 `//bindings/sqlite:sqlite_cgo`（SQLite 3.50.1，`bindings/sqlite/overlay.BUILD.bazel`）在 Android 动态链 `libsqliteJni.so`；DSN 集中强注 `_foreign_keys=1` + WAL（内存库因 `OMIT_SHARED_CACHE` 固定单连接）。Francis 走 `StandaloneSQLiteBacked` + `francis_sqlite3.patch`，在 `MaxHosts==1` 跳过 10 s 租约写盘与 UDP `3551` 监听（零 UDP 端口）。凭据由 `KeyStoreEnvelope` 加密存于 `files/webui-secrets.enc`。
- **静态资产与前端**：移出 `go:embed`——`//app/webui/ts:dist`（关 `precompress`）以 `ZIP_DEFLATED` 打包至 `assets/webui/`（改前端不重链 `libasl.webui.so`），`/__rosetta_fonts/*` 懒读 `AssetSlices.locateErofsSlice("fonts.erofs")`（零常驻 FD）；App 内 `DashboardBrowser` 本地拦截资产与字体，仅放行 `/api/*` 与 WS。

## 保留与裁剪边界

- **保留**：本机单环境（`environmentId="0"`）容器/镜像/BuildKit/Compose/GitOps、Trivy（`docker.sock` 扫描）、Copacetic、Rustic/两阶段恢复、11 渠道出站通知、`metrics-sampler` 与 11 个 Francis 工作流；省电默认 `pollingEnabled=false`、`vulnerabilityThreatIntelEnabled=false`。
- **已裁剪（勿恢复）**：`pkg/system/gpu.go`、远程多节点反向隧道（`pkg/agent`/`enrollment`/`tunnel.proto`）、入站 Webhooks、`environment-health`/`docker-client-refresh`、PostgreSQL、Podman/Swarm、SelfUpgrader、LDAP/OIDC/Passkey 与 OpenTelemetry。
- 保留上游 BSD-3-Clause [LICENSE.upstream](LICENSE.upstream)。
