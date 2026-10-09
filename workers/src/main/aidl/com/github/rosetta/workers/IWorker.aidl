package com.github.rosetta.workers;
import com.github.rosetta.workers.parcel.WorkerConnection;
import com.github.rosetta.workers.parcel.WorkerId;
interface IWorker {
    WorkerConnection connect();
    oneway void stop(in WorkerId expectedId);
}
