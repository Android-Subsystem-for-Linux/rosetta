package buildlogic.cache

import io.grpc.CallOptions
import io.grpc.Channel
import io.grpc.ClientInterceptors
import io.grpc.ManagedChannel
import io.grpc.Metadata
import io.grpc.MethodDescriptor
import io.grpc.Status
import io.grpc.StatusRuntimeException
import io.grpc.okhttp.OkHttpChannelBuilder
import io.grpc.stub.ClientCalls
import io.grpc.stub.MetadataUtils
import io.grpc.stub.StreamObserver
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.ByteArrayInputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.URI
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit

/**
 * In-process Bazel REAPI v2 gRPC remote cache client (`grpc://` and `grpcs://`) compatible with
 * BuildBuddy Cloud and standard REAPI v2 caches using `grpc-okhttp` without generated stubs.
 */
class GrpcReapiCacheClient(endpoint: String, instanceName: String, headers: Map<String, String>) :
    RemoteCacheClient {
    override val protocolName: String = "gRPC REAPI v2"

    private val managedChannel: ManagedChannel
    private val channel: Channel
    private val resourcePrefix: String
    private val resolvedInstanceName: String

    init {
        val uri = URI(endpoint)
        val scheme = uri.scheme?.lowercase()
            ?: throw IllegalArgumentException("Missing scheme in gRPC remote cache URL: $endpoint")
        val host = uri.host
            ?: throw IllegalArgumentException("Missing host in gRPC remote cache URL: $endpoint")
        val useTls = when (scheme) {
            "grpcs" -> true
            "grpc" -> false
            else -> throw IllegalArgumentException("Unsupported gRPC scheme '$scheme' in $endpoint")
        }
        val port = if (uri.port > 0) {
            uri.port
        } else if (useTls) {
            443
        } else {
            80
        }
        val pathInstance = uri.path?.trim('/').orEmpty()
        resolvedInstanceName = instanceName.ifEmpty { pathInstance }
        resourcePrefix = if (resolvedInstanceName.isEmpty()) "" else "$resolvedInstanceName/"

        val builder = OkHttpChannelBuilder.forAddress(host, port)
            .maxInboundMessageSize(MAX_INBOUND_MESSAGE_BYTES)
        if (useTls) {
            builder.useTransportSecurity()
        } else {
            builder.usePlaintext()
        }
        managedChannel = builder.build()
        channel = if (headers.isEmpty()) {
            managedChannel
        } else {
            val metadata = Metadata()
            for ((name, value) in headers) {
                val key = Metadata.Key.of(name.lowercase(), Metadata.ASCII_STRING_MARSHALLER)
                metadata.put(key, value)
            }
            ClientInterceptors.intercept(
                managedChannel,
                MetadataUtils.newAttachHeadersInterceptor(metadata),
            )
        }
    }

    override fun fetch(actionKey: String, maxBytes: Long, sink: File): Boolean {
        val action = ReapiWire.actionIdentity(actionKey)
        val request = ReapiWire.encodeGetActionResultRequest(resolvedInstanceName, action.digest)
        val resultBytes = try {
            ClientCalls.blockingUnaryCall(channel, GET_ACTION_RESULT, metaCallOptions(), request)
        } catch (e: StatusRuntimeException) {
            if (e.status.code == Status.Code.NOT_FOUND) return false
            throw e
        }

        val actionResult = ReapiWire.decodeActionResult(resultBytes)
        val blobDigest = actionResult.outputFiles.firstOrNull()?.digest ?: return false
        if (blobDigest.hash.length != 64 || blobDigest.sizeBytes < 0 ||
            blobDigest.sizeBytes > maxBytes
        ) {
            return false
        }

        return readBlob(blobDigest, maxBytes, sink)
    }

    override fun store(actionKey: String, payload: File, blobDigest: ReapiWire.Digest) {
        val action = ReapiWire.actionIdentity(actionKey)
        val missingHashes = findMissingHashes(listOf(blobDigest, action.digest))

        if (blobDigest.hash in missingHashes) {
            writeBlobFile(blobDigest, payload)
        }
        if (action.digest.hash in missingHashes) {
            try {
                writeBlobBytes(action.digest, action.actionBytes)
            } catch (e: RuntimeException) {
                if (isAuthFailure(e)) throw e
                // Best-effort Action blob upload for strict servers; non-auth failures do not abort AC update.
            }
        }

        val resultBytes = ReapiWire.encodeActionResult(ReapiWire.ENTRY_OUTPUT_PATH, blobDigest)
        val updateReq = ReapiWire.encodeUpdateActionResultRequest(
            resolvedInstanceName,
            action.digest,
            resultBytes,
        )
        ClientCalls.blockingUnaryCall(channel, UPDATE_ACTION_RESULT, metaCallOptions(), updateReq)
    }

    override fun isAuthFailure(error: Throwable): Boolean {
        val status = findStatusRuntime(error)?.status?.code ?: return false
        return status == Status.Code.UNAUTHENTICATED || status == Status.Code.PERMISSION_DENIED
    }

    override fun close() {
        managedChannel.shutdown()
        try {
            if (!managedChannel.awaitTermination(5, TimeUnit.SECONDS)) {
                managedChannel.shutdownNow()
            }
        } catch (_: InterruptedException) {
            managedChannel.shutdownNow()
            Thread.currentThread().interrupt()
        }
    }

    private fun readBlob(digest: ReapiWire.Digest, maxBytes: Long, sink: File): Boolean {
        val resourceName = "${resourcePrefix}blobs/${digest.hash}/${digest.sizeBytes}"
        val readReq = ReapiWire.encodeReadRequest(resourceName)
        val responses = ClientCalls.blockingServerStreamingCall(
            channel,
            BYTESTREAM_READ,
            streamCallOptions(),
            readReq,
        )
        val md = MessageDigest.getInstance("SHA-256")
        var total = 0L
        try {
            BufferedOutputStream(FileOutputStream(sink)).use { out ->
                while (responses.hasNext()) {
                    val chunk = ReapiWire.decodeReadResponse(responses.next())
                    if (chunk.isEmpty()) continue
                    total += chunk.size
                    if (total > maxBytes) {
                        return false
                    }
                    md.update(chunk)
                    out.write(chunk)
                }
            }
        } catch (e: StatusRuntimeException) {
            if (e.status.code == Status.Code.NOT_FOUND) return false
            throw e
        }

        val actualHash = ReapiWire.toHex(md.digest())
        if (total != digest.sizeBytes || actualHash != digest.hash) {
            throw IOException(
                "CAS digest mismatch for ${digest.hash}: " +
                    "expected ${digest.sizeBytes}B/${digest.hash}, got ${total}B/$actualHash",
            )
        }
        return true
    }

    private fun findMissingHashes(digests: List<ReapiWire.Digest>): Set<String> {
        val req = ReapiWire.encodeFindMissingBlobsRequest(resolvedInstanceName, digests)
        val resp = ClientCalls.blockingUnaryCall(
            channel,
            FIND_MISSING_BLOBS,
            metaCallOptions(),
            req,
        )
        return ReapiWire.decodeFindMissingBlobsResponse(resp).mapTo(hashSetOf()) { it.hash }
    }

    private fun writeBlobFile(digest: ReapiWire.Digest, file: File) {
        BufferedInputStream(FileInputStream(file)).use { input ->
            writeBlobStream(digest, input)
        }
    }

    private fun writeBlobBytes(digest: ReapiWire.Digest, bytes: ByteArray) {
        ByteArrayInputStream(bytes).use { input ->
            writeBlobStream(digest, input)
        }
    }

    private fun writeBlobStream(digest: ReapiWire.Digest, input: InputStream) {
        val uploadId = UUID.randomUUID()
        val resourceName =
            "${resourcePrefix}uploads/$uploadId/blobs/${digest.hash}/${digest.sizeBytes}"
        val future = CompletableFuture<Long>()
        val responseObserver = object : StreamObserver<ByteArray> {
            private var committed = -1L

            override fun onNext(value: ByteArray) {
                committed = ReapiWire.decodeWriteResponse(value)
            }

            override fun onError(t: Throwable) {
                future.completeExceptionally(t)
            }

            override fun onCompleted() {
                future.complete(committed)
            }
        }

        val call = channel.newCall(BYTESTREAM_WRITE, streamCallOptions())
        val requestObserver = ClientCalls.asyncClientStreamingCall(call, responseObserver)
        try {
            sendChunks(resourceName, digest.sizeBytes, input, requestObserver)
            requestObserver.onCompleted()
            val committed = future.get(STREAM_DEADLINE_SECONDS, TimeUnit.SECONDS)
            if (committed >= 0 && committed != digest.sizeBytes) {
                throw IOException(
                    "ByteStream short commit for ${digest.hash}: committed=$committed expected=${digest.sizeBytes}",
                )
            }
        } catch (e: ExecutionException) {
            val cause = e.cause ?: e
            if (findStatusRuntime(cause)?.status?.code == Status.Code.ALREADY_EXISTS) {
                return
            }
            if (cause is RuntimeException) throw cause
            throw IOException("ByteStream write failed for ${digest.hash}", cause)
        } catch (e: RuntimeException) {
            requestObserver.onError(e)
            if (findStatusRuntime(e)?.status?.code == Status.Code.ALREADY_EXISTS) {
                return
            }
            throw e
        } catch (e: Exception) {
            call.cancel("ByteStream write aborted", e)
            throw e
        }
    }

    private fun sendChunks(
        resourceName: String,
        expectedSize: Long,
        input: InputStream,
        requestObserver: StreamObserver<ByteArray>,
    ) {
        if (expectedSize == 0L) {
            val req = ReapiWire.encodeWriteRequest(resourceName, 0L, true, ByteArray(0), 0, 0)
            requestObserver.onNext(req)
            return
        }
        val buf = ByteArray(WRITE_CHUNK_BYTES)
        var offset = 0L
        var first = true
        while (offset < expectedSize) {
            val toRead = minOf(buf.size.toLong(), expectedSize - offset).toInt()
            val read = readFully(input, buf, toRead)
            if (read <= 0) {
                throw IOException(
                    "Unexpected EOF while uploading CAS blob at offset $offset/$expectedSize",
                )
            }
            val isLast = offset + read == expectedSize
            val req = ReapiWire.encodeWriteRequest(
                resourceName = if (first) resourceName else "",
                writeOffset = offset,
                finishWrite = isLast,
                data = buf,
                offset = 0,
                length = read,
            )
            requestObserver.onNext(req)
            offset += read
            first = false
        }
    }

    private fun readFully(input: InputStream, buf: ByteArray, limit: Int): Int {
        var total = 0
        while (total < limit) {
            val n = input.read(buf, total, limit - total)
            if (n < 0) break
            total += n
        }
        return total
    }

    private fun metaCallOptions(): CallOptions =
        CallOptions.DEFAULT.withDeadlineAfter(META_DEADLINE_SECONDS, TimeUnit.SECONDS)

    private fun streamCallOptions(): CallOptions =
        CallOptions.DEFAULT.withDeadlineAfter(STREAM_DEADLINE_SECONDS, TimeUnit.SECONDS)

    private fun findStatusRuntime(error: Throwable?): StatusRuntimeException? {
        var cur = error
        while (cur != null) {
            if (cur is StatusRuntimeException) return cur
            cur = cur.cause
        }
        return null
    }

    private object ByteArrayMarshaller : MethodDescriptor.Marshaller<ByteArray> {
        override fun stream(value: ByteArray): InputStream = ByteArrayInputStream(value)

        override fun parse(stream: InputStream): ByteArray = stream.readAllBytes()
    }

    companion object {
        private const val WRITE_CHUNK_BYTES = 1024 * 1024
        private const val MAX_INBOUND_MESSAGE_BYTES = 16 * 1024 * 1024
        private const val META_DEADLINE_SECONDS = 30L
        private const val STREAM_DEADLINE_SECONDS = 120L

        private val GET_ACTION_RESULT = unaryMethod(ReapiWire.METHOD_GET_ACTION_RESULT)
        private val UPDATE_ACTION_RESULT = unaryMethod(ReapiWire.METHOD_UPDATE_ACTION_RESULT)
        private val FIND_MISSING_BLOBS = unaryMethod(ReapiWire.METHOD_FIND_MISSING_BLOBS)
        private val BYTESTREAM_READ = MethodDescriptor.newBuilder<ByteArray, ByteArray>()
            .setType(MethodDescriptor.MethodType.SERVER_STREAMING)
            .setFullMethodName(ReapiWire.METHOD_BYTESTREAM_READ)
            .setRequestMarshaller(ByteArrayMarshaller)
            .setResponseMarshaller(ByteArrayMarshaller)
            .build()
        private val BYTESTREAM_WRITE = MethodDescriptor.newBuilder<ByteArray, ByteArray>()
            .setType(MethodDescriptor.MethodType.CLIENT_STREAMING)
            .setFullMethodName(ReapiWire.METHOD_BYTESTREAM_WRITE)
            .setRequestMarshaller(ByteArrayMarshaller)
            .setResponseMarshaller(ByteArrayMarshaller)
            .build()

        private fun unaryMethod(fullName: String): MethodDescriptor<ByteArray, ByteArray> =
            MethodDescriptor.newBuilder<ByteArray, ByteArray>()
                .setType(MethodDescriptor.MethodType.UNARY)
                .setFullMethodName(fullName)
                .setRequestMarshaller(ByteArrayMarshaller)
                .setResponseMarshaller(ByteArrayMarshaller)
                .build()
    }
}
