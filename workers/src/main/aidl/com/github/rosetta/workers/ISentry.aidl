package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.IExecSession;
import com.github.rosetta.workers.ISentryHost;
import com.github.rosetta.workers.parcel.MemoryUsage;
import com.github.rosetta.workers.parcel.SentryState;
import com.github.rosetta.workers.parcel.ProcessList;
import com.github.rosetta.workers.parcel.SentryChildren;
import com.github.rosetta.workers.parcel.WorkerId;
interface ISentry {
    SentryState initialize(in ISentryHost host);
    SentryState reconnectHost(in ISentryHost host);
    SentryChildren children();
    void trimIdleExecutors();
    void start(in ParcelFileDescriptor[] stdio);
    void pause();
    void resume();
    void checkpoint(String imagePath, boolean leaveRunning);
    void restore(String imagePath, in ParcelFileDescriptor[] stdio);
    void signal(int signo, boolean all);
    oneway void stop();
    SentryState state();
    ProcessList processes();
    MemoryUsage memoryUsage(boolean full);
    String readCgroupControl(String controller, String groupPath, String name);
    void writeCgroupControl(String controller, String groupPath, String name, String value);
    IExecSession exec(in String[] argv, in ParcelFileDescriptor[] stdio);
}
