package com.github.rosetta.processes;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.processes.parcel.ExecutorBinding;
import com.github.rosetta.processes.parcel.ExecutorBootstrap;
import com.github.rosetta.processes.parcel.GoferBinding;
interface ISentryHost {
 ExecutorBinding spawnAddressSpace(in ExecutorBootstrap resources, in ParcelFileDescriptor memoryFile, in ParcelFileDescriptor control);
 GoferBinding spawnGofer();
 void containerExited(int code);
}
