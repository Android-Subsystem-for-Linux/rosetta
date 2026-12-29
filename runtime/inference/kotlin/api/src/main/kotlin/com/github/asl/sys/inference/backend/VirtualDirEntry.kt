package com.github.asl.sys.inference.backend

/**
 * Single whitelisted file entry inside a [VirtualTarZstDir], recording its exact uncompressed
 * byte length for zero-decompression `stat` queries and decompression verification.
 */
data class VirtualDirEntry(val name: String, val uncompressedSize: Long)
