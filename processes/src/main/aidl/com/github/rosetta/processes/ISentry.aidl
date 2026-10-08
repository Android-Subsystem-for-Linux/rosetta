package com.github.rosetta.processes;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.processes.IExecSession;
import com.github.rosetta.processes.ISentryHost;
import com.github.rosetta.processes.IHostPlatform;
import com.github.rosetta.processes.parcel.SentryDescription;
import com.github.rosetta.processes.parcel.SentryBootstrap;
import com.github.rosetta.processes.parcel.SentryState;
import com.github.rosetta.processes.parcel.SentryChildren;
import com.github.rosetta.processes.parcel.SystemId;
import com.github.rosetta.processes.parcel.SandboxId;
interface ISentry {
 SentryDescription describeProcess();
 SentryState initialize(in SentryBootstrap resources, in ISentryHost host, in IHostPlatform platform);
 SentryState reconnectHost(in ISentryHost host, in IHostPlatform platform);
 SentryChildren children();
 void trimIdleExecutors();
 void start(in ParcelFileDescriptor[] stdio);
 void pause();
 void resume();
 void signal(int signo, boolean all);
 oneway void stop();
 oneway void releaseGofer(in SystemId id);
 oneway void releaseExecutor(in SandboxId id);
 SentryState state();
 IExecSession exec(in String[] argv, in ParcelFileDescriptor[] stdio);
}
