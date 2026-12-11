package com.github.rosetta.worker;
import com.github.rosetta.worker.IWorkerHost;
import com.github.rosetta.worker.parcel.ParcelCancellableContinuation;
import com.github.rosetta.worker.parcel.ParcelUnit;
import com.github.rosetta.worker.parcel.ParcelableList;
import com.github.rosetta.worker.parcel.WorkerConnection;
import com.github.rosetta.worker.parcel.WorkerId;
import com.github.rosetta.worker.parcel.WorkerRef;
@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface IWorker {
    oneway void connect(in ParcelCancellableContinuation<WorkerConnection> cont);
    /* 创建后与 Supervisor 重启后各交付一次；后一次代替前一次。 */
    oneway void attachHost(IWorkerHost host, in ParcelCancellableContinuation<ParcelUnit> cont);
    /* 它自己绑定的子 Worker，供重启后的 Supervisor 核对原 Binder 后认养。 */
    oneway void children(in ParcelCancellableContinuation<ParcelableList<WorkerRef>> cont);
    /* 组件用尽时释放可以重建的子 Worker，例如空闲的 executor。 */
    oneway void trim(in ParcelCancellableContinuation<ParcelUnit> cont);
    oneway void stop(in WorkerId expectedId);
}
