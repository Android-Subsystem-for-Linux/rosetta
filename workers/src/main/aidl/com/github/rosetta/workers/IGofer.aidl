package com.github.rosetta.workers;
import com.github.rosetta.workers.parcel.MountSpec;
import com.github.rosetta.workers.parcel.MountResult;
interface IGofer {
    MountResult[] attachMounts(in List<MountSpec> sources);
}
