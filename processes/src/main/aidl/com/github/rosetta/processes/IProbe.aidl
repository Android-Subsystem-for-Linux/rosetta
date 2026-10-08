package com.github.rosetta.processes;
import android.os.ParcelFileDescriptor;
/* Fixed 4KiB receiver for one Supervisor-owned probe operation. */
interface IProbe {
    int testSharedFile(in ParcelFileDescriptor file);
    oneway void stop();
}
