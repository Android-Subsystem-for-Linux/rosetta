package com.github.rosetta.sys.core;
/* 容器引擎角色。Docker API 在它自己的 docker.sock 与抽象 socket 上，不经 Binder；
 * 本接口提供配置热重载与镜像源探测等通用引擎管理能力。 */
interface IEngine {
    /* dockerd 监听的 Unix socket 路径。 */
    String socketPath();
    /* 读取当前 daemon.json 内容。 */
    String readConfig();
    /* 校验并原子写入 daemon.json，随后向 dockerd 发送 SIGHUP 热重载。 */
    void updateConfig(String configJson);
    /* 由引擎进程执行镜像源连通性分步探测（DNS/TCP/TLS/v2/auth/manifest），返回 JSON。 */
    String probeRegistry(String target);
}
