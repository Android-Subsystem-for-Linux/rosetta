package com.github.rosetta.processes;
import com.github.rosetta.processes.parcel.GoferDescription;
import com.github.rosetta.processes.parcel.MountSpec;
import com.github.rosetta.processes.parcel.MountResult;
interface IGofer {
 GoferDescription describeProcess();
 MountResult[] attachMounts(in List<MountSpec> sources);
 oneway void stop();
}
