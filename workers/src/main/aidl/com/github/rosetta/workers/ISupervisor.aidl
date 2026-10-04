/* 根对象(supervisor 宿主):容器生命周期唯一入口 + 管理面查询。
 * 客户端 = UI 与 runsc 桥;容器级操作一律在 IContainer 上,不在根上。 */
package com.github.rosetta.workers;

import com.github.rosetta.workers.IContainer;
import com.github.rosetta.workers.ISystem;
import com.github.rosetta.workers.ISandbox;
import com.github.rosetta.workers.parcel.WorkerIdentity;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.parcel.CacheKey;
import com.github.rosetta.workers.parcel.ContainerParams;
import com.github.rosetta.workers.parcel.ContainerInfo;
import com.github.rosetta.workers.parcel.WorkerInfo;

interface ISupervisor {
    /* 入向线程记录驱动 UID/PID;只接受预先保留的组件/请求。 */
    void registerSystem(in WorkerIdentity identity, in ISystem system);
    void registerSandbox(in WorkerIdentity identity, in ISandbox sandbox);
    @nullable ParcelFileDescriptor openCacheRead(in CacheKey key);
    @nullable ParcelFileDescriptor openCacheWrite(in CacheKey key);
    /* 创建容器:落 SQLite、拉起 sentry(含 specJson 的 SpawnParams)、
     * ISentry.attach 完成 stage、拉起 gofer,返回容器对象。 */
    IContainer createContainer(in ContainerParams params);

    /* 按 id 取回既有容器对象(代理可重建,客户端不该重复 create);
     * 不存在返回 null。 */
    IContainer getContainer(String containerId);

    /* 容器枚举(runsc list、UI 控制台)。 */
    List<ContainerInfo> listContainers();

    /* 管理面观测:slot/角色/归属/存活(恢复对账、诊断、卡死定位)。 */
    List<WorkerInfo> listWorkers();

    /* 运维兜底:native 卡死但 binding 活着时处死;slot 复用前必调。 */
    void killWorker(String workerId);

    /* 协议版本(runsc 桥握手校验,防 APK 与外挂 runsc 不同步)。 */
    int version();
}
