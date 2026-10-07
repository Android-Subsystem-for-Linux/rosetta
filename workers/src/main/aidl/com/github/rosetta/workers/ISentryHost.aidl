package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.workers.parcel.AddressSpaceInfo;
import com.github.rosetta.workers.parcel.ExecutorConfig;
import com.github.rosetta.workers.parcel.GoferInfo;
/* Container-scoped child creation and exit reporting only. */
interface ISentryHost {
    AddressSpaceInfo spawnAddressSpace(in ExecutorConfig config, in ParcelFileDescriptor memoryFile, in ParcelFileDescriptor control);
    GoferInfo spawnGofer();
    void containerExited(int code);
}
