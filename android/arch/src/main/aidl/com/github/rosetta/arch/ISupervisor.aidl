package com.github.rosetta.arch;
import com.github.rosetta.arch.parcel.NamedWorker;
import com.github.rosetta.arch.parcel.SpawnedWorker;
import com.github.rosetta.arch.parcel.WorkerId;
import com.github.rosetta.arch.parcel.WorkerInfo;
import com.github.rosetta.arch.parcel.WorkerRequest;
/* Supervisor 只管理 Worker 进程树：创建、查询与停止顶层 Worker。子 Worker 由父进程经
 * IWorkerHost 创建，父进程死亡或停止时一并停止。 */
interface ISupervisor {
    /* 创建顶层 Worker。name 非空时在顶层唯一，已存在时报错。 */
    SpawnedWorker spawn(in WorkerRequest request);
    /* 名为 name 的顶层 Worker，没有时为 null。意外死亡的仍在，endpoint 为 null，直到 stopWorker。 */
    NamedWorker find(String name);
    List<WorkerInfo> listWorkers();
    /* 停止 Worker 与它的后代并等待它们死亡，然后删除记录。 */
    void stopWorker(in WorkerId id);
}
