package com.github.rosetta.workers;
import com.github.rosetta.proto.hosted.Features;
import com.github.rosetta.workers.IContainer;
import com.github.rosetta.workers.parcel.ContainerParams;
import com.github.rosetta.workers.parcel.ContainerInfo;
import com.github.rosetta.workers.parcel.ParcelProtobufMessage;
import com.github.rosetta.workers.parcel.WorkerId;
import com.github.rosetta.workers.parcel.WorkerInfo;
interface ISupervisor {
    IContainer createContainer(in ContainerParams params);
    IContainer getContainer(String containerId);
    List<ContainerInfo> listContainers();
    List<String> listPlatforms();
    ParcelProtobufMessage<Features> features();
    List<WorkerInfo> listWorkers();
    void stopWorker(in WorkerId id);
    /* 同进程 SupervisorPlugin 的 Binder 接口;等待该插件启动完成,未知名字或启动失败时报错。 */
    IBinder plugin(String name);
}
