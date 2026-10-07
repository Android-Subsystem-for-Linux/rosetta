package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
/* One global resolution; 0=MEMFD, 1=UNLINKED_FILE. */
interface IHostPlatform {
    int resolveMemoryBackend(in ParcelFileDescriptor sampleMemfd);
}
