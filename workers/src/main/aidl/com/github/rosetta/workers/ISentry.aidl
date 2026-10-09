package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.IExecSession;
import com.github.rosetta.workers.ISentryHost;
import com.github.rosetta.workers.parcel.SentryBootstrap;
import com.github.rosetta.workers.parcel.SentryState;
import com.github.rosetta.workers.parcel.SentryChildren;
import com.github.rosetta.workers.parcel.WorkerId;
interface ISentry {
    SentryState initialize(in SentryBootstrap resources, in ISentryHost host);
    SentryState reconnectHost(in ISentryHost host);
    SentryChildren children();
    void trimIdleExecutors();
    void start(in ParcelFileDescriptor[] stdio);
    void pause();
    void resume();
    void signal(int signo, boolean all);
    oneway void stop();
    void releaseGofer(in WorkerId id);
    void releaseExecutor(in WorkerId id);
    SentryState state();
    IExecSession exec(in String[] argv, in ParcelFileDescriptor[] stdio);
}
