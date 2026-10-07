package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
/* One-shot isolated receiver, always testing a fixed 4KiB page. */
interface IMemoryProbe {
    int testSharedFile(in ParcelFileDescriptor file);
}
