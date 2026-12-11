package com.github.rosetta.worker;
import com.github.rosetta.worker.parcel.ParcelCancellableContinuation;
import com.github.rosetta.worker.parcel.NamedWorker;
import com.github.rosetta.worker.parcel.ParcelUnit;
import com.github.rosetta.worker.parcel.ParcelableList;
import com.github.rosetta.worker.parcel.SpawnedWorker;
import com.github.rosetta.worker.parcel.WorkerId;
import com.github.rosetta.worker.parcel.WorkerInfo;
import com.github.rosetta.worker.parcel.WorkerRequest;
/* Supervisor 只管理 Worker 进程树：创建、查询与停止顶层 Worker。子 Worker 由父进程经
 * IWorkerHost 创建，父进程死亡或停止时一并停止。 */
@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface ISupervisor {
    /* 创建顶层 Worker。name 非空时在顶层唯一，已存在时报错。 */
    oneway void spawn(in WorkerRequest request, in ParcelCancellableContinuation<SpawnedWorker> cont);
    /* 名为 name 的顶层 Worker，没有时为 null。意外死亡的仍在，endpoint 为 null，直到 stopWorker。 */
    @JavaPassthrough(annotation="@androidx.annotation.Nullable")
    oneway void find(String name, in ParcelCancellableContinuation<NamedWorker> cont);
    oneway void listWorkers(in ParcelCancellableContinuation<ParcelableList<WorkerInfo>> cont);
    /* 停止 Worker 与它的后代并等待它们死亡，然后删除记录。 */
    oneway void stopWorker(in WorkerId id, in ParcelCancellableContinuation<ParcelUnit> cont);
}
