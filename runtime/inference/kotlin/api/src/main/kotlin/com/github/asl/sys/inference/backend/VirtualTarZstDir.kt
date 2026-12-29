package com.github.asl.sys.inference.backend

import android.os.ParcelFileDescriptor

/**
 * Descriptor for a read-only virtual directory served directly from a `ZIP_STORED` `.tar.zst`
 * asset slice via PLT file-I/O hooks and on-demand sealed `memfd` decompression.
 *
 * Ownership of [archiveFd] transfers to `InferenceSession`, which either detaches it into the
 * native inference server or closes it on failure.
 */
data class VirtualTarZstDir(
    val mountPrefix: String,
    val archiveFd: ParcelFileDescriptor,
    val archiveOffset: Long,
    val archiveLength: Long,
    val zstdWindowLogMax: Int,
    val callerLibPrefixes: List<String>,
    val entries: List<VirtualDirEntry>,
)
