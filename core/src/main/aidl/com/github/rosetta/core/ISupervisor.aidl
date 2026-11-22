package com.github.rosetta.core;
import com.github.rosetta.proto.hosted.Features;
import com.github.rosetta.core.IContainer;
import com.github.rosetta.core.parcel.ContainerParams;
import com.github.rosetta.core.parcel.ContainerInfo;
import com.github.rosetta.core.parcel.ParcelProtobufMessage;
import com.github.rosetta.core.parcel.WorkerId;
import com.github.rosetta.core.parcel.WorkerInfo;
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
