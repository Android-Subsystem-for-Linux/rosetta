package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.IExecSession;
import com.github.rosetta.workers.ISentryHost;
import com.github.rosetta.workers.IHostPlatform;
import com.github.rosetta.workers.parcel.WorkerIdentity;
import com.github.rosetta.workers.parcel.SentryRuntimeConfig;
import com.github.rosetta.workers.parcel.SentryState;
import com.github.rosetta.workers.parcel.WorkerLease;
interface ISentry {
    WorkerIdentity describeProcess();
    SentryState initialize(in SentryRuntimeConfig bootstrap, in ISentryHost host, in IHostPlatform platform);
    SentryState reconnectHost(in ISentryHost host, in IHostPlatform platform);
    List<WorkerLease> childBindings();
    void start(in ParcelFileDescriptor[] stdio);
    void pause();
    void resume();
    void signal(int signo, boolean all);
    oneway void stop();
    oneway void releaseChild(String workerId);
    SentryState state();
    IExecSession exec(in String[] argv, in ParcelFileDescriptor[] stdio);
}
