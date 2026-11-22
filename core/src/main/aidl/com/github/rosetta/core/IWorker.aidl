package com.github.rosetta.core;
import com.github.rosetta.core.parcel.WorkerConnection;
import com.github.rosetta.core.parcel.WorkerId;
interface IWorker {
    WorkerConnection connect();
    oneway void stop(in WorkerId expectedId);
}
