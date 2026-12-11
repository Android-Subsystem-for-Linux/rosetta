package com.github.rosetta.worker;
import com.github.rosetta.worker.parcel.AssetFileResult;
import com.github.rosetta.worker.parcel.ParcelCancellableContinuation;
import com.github.rosetta.worker.parcel.ParcelUnit;
import com.github.rosetta.worker.parcel.SpawnedWorker;
import com.github.rosetta.worker.parcel.WorkerId;
import com.github.rosetta.worker.parcel.WorkerRequest;
/* Supervisor 交给每个 Worker 的一个对象，对象本身确定调用方。 */
@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface IWorkerHost {
    /* 创建这个 Worker 的子 Worker。 */
    oneway void spawn(in WorkerRequest request, in ParcelCancellableContinuation<SpawnedWorker> cont);
    /* 停止这个 Worker 的一个子 Worker 与它的后代，并等待它们死亡。 */
    oneway void stop(in WorkerId child, in ParcelCancellableContinuation<ParcelUnit> cont);
    /* 记录这个 Worker 的退出码；命名的顶层 Worker 死亡后保留它，没有记录时为 128 + SIGKILL。 */
    oneway void exited(int code, in ParcelCancellableContinuation<ParcelUnit> cont);
    /* Supervisor 持有的资源 FD 的副本：AppFuse 代理，或 cache 中已 unlink 的副本。 */
    oneway void openAssetFd(String name, in ParcelCancellableContinuation<AssetFileResult> cont);
}
