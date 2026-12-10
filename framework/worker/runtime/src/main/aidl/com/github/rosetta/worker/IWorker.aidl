package com.github.rosetta.worker;
import com.github.rosetta.worker.IWorkerHost;
import com.github.rosetta.worker.parcel.AsyncReply;
import com.github.rosetta.worker.parcel.ParcelUnit;
import com.github.rosetta.worker.parcel.ParcelableList;
import com.github.rosetta.worker.parcel.WorkerConnection;
import com.github.rosetta.worker.parcel.WorkerId;
import com.github.rosetta.worker.parcel.WorkerRef;
@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface IWorker {
    oneway void connect(in AsyncReply<WorkerConnection> reply);
    /* 创建后与 Supervisor 重启后各交付一次；后一次代替前一次。 */
    oneway void attachHost(IWorkerHost host, in AsyncReply<ParcelUnit> reply);
    /* 它自己绑定的子 Worker，供重启后的 Supervisor 核对原 Binder 后认养。 */
    oneway void children(in AsyncReply<ParcelableList<WorkerRef>> reply);
    /* 组件用尽时释放可以重建的子 Worker，例如空闲的 executor。 */
    oneway void trim(in AsyncReply<ParcelUnit> reply);
    oneway void stop(in WorkerId expectedId);
}
