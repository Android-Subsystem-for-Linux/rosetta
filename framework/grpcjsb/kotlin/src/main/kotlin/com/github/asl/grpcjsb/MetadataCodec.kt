package com.github.asl.grpcjsb

import com.github.asl.grpcjsb.proto.MetadataEntry
import com.google.protobuf.ByteString
import io.grpc.Metadata
import java.util.Locale

internal object MetadataCodec {
    fun toGrpc(entries: List<MetadataEntry>): Metadata {
        val metadata = Metadata()
        for (entry in entries) {
            val key = entry.key.lowercase(Locale.ROOT)
            if (key.isEmpty()) continue
            val isBinary = key.endsWith(Metadata.BINARY_HEADER_SUFFIX)
            try {
                when (entry.valueCase) {
                    MetadataEntry.ValueCase.BINARY if isBinary -> {
                        val grpcKey = Metadata.Key.of(key, Metadata.BINARY_BYTE_MARSHALLER)
                        metadata.put(grpcKey, entry.binary.toByteArray())
                    }

                    MetadataEntry.ValueCase.TEXT if !isBinary -> {
                        val grpcKey = Metadata.Key.of(key, Metadata.ASCII_STRING_MARSHALLER)
                        metadata.put(grpcKey, entry.text)
                    }

                    else -> Unit
                }
            } catch (_: IllegalArgumentException) {
                // Skip headers with keys illegal in gRPC Metadata rather than aborting the call.
            }
        }
        return metadata
    }

    fun toProto(metadata: Metadata?): List<MetadataEntry> {
        if (metadata == null) return emptyList()
        val entries = ArrayList<MetadataEntry>()
        for (key in metadata.keys()) {
            if (key.endsWith(Metadata.BINARY_HEADER_SUFFIX)) {
                val grpcKey = Metadata.Key.of(key, Metadata.BINARY_BYTE_MARSHALLER)
                metadata.getAll(grpcKey)?.forEach { bytes ->
                    entries += MetadataEntry.newBuilder()
                        .setKey(key)
                        .setBinary(ByteString.copyFrom(bytes))
                        .build()
                }
            } else {
                val grpcKey = Metadata.Key.of(key, Metadata.ASCII_STRING_MARSHALLER)
                metadata.getAll(grpcKey)?.forEach { text ->
                    entries += MetadataEntry.newBuilder()
                        .setKey(key)
                        .setText(text)
                        .build()
                }
            }
        }
        return entries
    }
}
