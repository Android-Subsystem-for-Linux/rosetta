package com.github.rosetta.processes;
import com.github.rosetta.processes.IContainer;
import com.github.rosetta.processes.parcel.ContainerParams;
import com.github.rosetta.processes.parcel.ContainerInfo;
import com.github.rosetta.processes.parcel.SystemId;
import com.github.rosetta.processes.parcel.SandboxId;
import com.github.rosetta.processes.parcel.SystemInfo;
import com.github.rosetta.processes.parcel.SandboxInfo;
interface ISupervisor {
 IContainer createContainer(in ContainerParams params);
 IContainer getContainer(String containerId);
 List<ContainerInfo> listContainers();
 List<SystemInfo> listSystems();
 List<SandboxInfo> listSandboxes();
 void stopSystem(in SystemId id);
 void stopSandbox(in SandboxId id);
}
