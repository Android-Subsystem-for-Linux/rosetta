package com.github.rosetta.sys.core;
import com.github.rosetta.worker.parcel.ParcelCancellableContinuation;
import com.github.rosetta.worker.parcel.ParcelableSlz;
import com.github.rosetta.worker.parcel.ParcelUnit;
/* 容器引擎角色。Docker API 在它自己的 docker.sock 与抽象 socket 上，不经 Binder；
 * 本接口提供配置热重载与镜像源探测等通用引擎管理能力。 */
@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface IEngine {
    /* dockerd 监听的 Unix socket 路径。 */
    oneway void socketPath(in ParcelCancellableContinuation<ParcelableSlz<String>> cont);
    /* 读取当前 daemon.json 内容。 */
    oneway void readConfig(in ParcelCancellableContinuation<ParcelableSlz<String>> cont);
    /* 校验并原子写入 daemon.json，随后向 dockerd 发送 SIGHUP 热重载。 */
    oneway void updateConfig(String configJson, in ParcelCancellableContinuation<ParcelUnit> cont);
    /* 由引擎进程执行镜像源连通性分步探测（DNS/TCP/TLS/v2/auth/manifest），返回 JSON。 */
    oneway void probeRegistry(String target, in ParcelCancellableContinuation<ParcelableSlz<String>> cont);
}
