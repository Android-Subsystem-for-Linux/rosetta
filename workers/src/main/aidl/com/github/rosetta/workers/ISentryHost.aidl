package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.parcel.ExecutorBinding;
import com.github.rosetta.workers.parcel.ExecutorBootstrap;
import com.github.rosetta.workers.parcel.GoferBinding;
interface ISentryHost {
 ExecutorBinding spawnAddressSpace(in ExecutorBootstrap resources, in ParcelFileDescriptor memoryFile, in ParcelFileDescriptor control, in ParcelFileDescriptor kill);
 GoferBinding spawnGofer();
 void containerExited(int code);
}
