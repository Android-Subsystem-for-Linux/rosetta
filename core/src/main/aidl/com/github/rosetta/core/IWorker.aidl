package com.github.rosetta.core;
import com.github.rosetta.core.IWorkerHost;
import com.github.rosetta.core.parcel.WorkerConnection;
import com.github.rosetta.core.parcel.WorkerId;
import com.github.rosetta.core.parcel.WorkerRef;
interface IWorker {
    WorkerConnection connect();
    /* 创建后与 Supervisor 重启后各交付一次；后一次代替前一次。 */
    void attachHost(IWorkerHost host);
    /* 它自己绑定的子 Worker，供重启后的 Supervisor 核对原 Binder 后认养。 */
    List<WorkerRef> children();
    /* 组件用尽时释放可以重建的子 Worker，例如空闲的 executor。 */
    void trim();
    oneway void stop(in WorkerId expectedId);
}
