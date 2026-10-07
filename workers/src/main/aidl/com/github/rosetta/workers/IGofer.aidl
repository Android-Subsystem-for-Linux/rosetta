package com.github.rosetta.workers;
import com.github.rosetta.workers.parcel.WorkerIdentity;
import com.github.rosetta.workers.parcel.GoferRuntimeConfig;
import com.github.rosetta.workers.parcel.MountSpec;
import com.github.rosetta.workers.parcel.MountResult;
interface IGofer {
    WorkerIdentity describeProcess();
    void initialize(in GoferRuntimeConfig bootstrap);
    MountResult[] attachMounts(in List<MountSpec> sources);
    oneway void stop();
}
