package com.github.rosetta.workers;
import com.github.rosetta.workers.IContainer;
import com.github.rosetta.workers.parcel.ContainerParams;
import com.github.rosetta.workers.parcel.ContainerInfo;
import com.github.rosetta.workers.parcel.WorkerId;
import com.github.rosetta.workers.parcel.WorkerInfo;
interface ISupervisor {
    IContainer createContainer(in ContainerParams params);
    IContainer getContainer(String containerId);
    List<ContainerInfo> listContainers();
    List<String> listPlatforms();
    List<WorkerInfo> listWorkers();
    void stopWorker(in WorkerId id);
}
