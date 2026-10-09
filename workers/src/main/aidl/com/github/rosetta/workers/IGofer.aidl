package com.github.rosetta.workers;
import com.github.rosetta.workers.parcel.MountDelivery;
interface IGofer {
    MountDelivery attachMounts(in byte[] request);
}
