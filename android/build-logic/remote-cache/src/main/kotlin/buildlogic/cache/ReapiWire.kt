package buildlogic.cache

import com.google.protobuf.CodedInputStream
import com.google.protobuf.CodedOutputStream
import com.google.protobuf.WireFormat
import java.io.ByteArrayOutputStream
import java.security.MessageDigest

/**
 * Minimal wire-format codec for Bazel REAPI v2 (`ActionCache`, `ContentAddressableStorage`) and
 * `google.bytestream.ByteStream`, built directly on `protobuf-java` without code generation.
 */
object ReapiWire {
    const val METHOD_GET_ACTION_RESULT =
        "build.bazel.remote.execution.v2.ActionCache/GetActionResult"
    const val METHOD_UPDATE_ACTION_RESULT =
        "build.bazel.remote.execution.v2.ActionCache/UpdateActionResult"
    const val METHOD_FIND_MISSING_BLOBS =
        "build.bazel.remote.execution.v2.ContentAddressableStorage/FindMissingBlobs"
    const val METHOD_BYTESTREAM_READ = "google.bytestream.ByteStream/Read"
    const val METHOD_BYTESTREAM_WRITE = "google.bytestream.ByteStream/Write"

    const val ENTRY_OUTPUT_PATH = "entry.tgz"
    private const val ACTION_SALT_PREFIX = "gradle-cache-v1:"

    data class Digest(val hash: String, val sizeBytes: Long)

    data class OutputFile(val path: String, val digest: Digest)

    data class ActionResult(val outputFiles: List<OutputFile>)

    data class ActionIdentity(val actionBytes: ByteArray, val digest: Digest)

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        return toHex(digest)
    }

    fun toHex(bytes: ByteArray): String {
        val chars = CharArray(bytes.size * 2)
        val hex = "0123456789abcdef"
        for (i in bytes.indices) {
            val v = bytes[i].toInt() and 0xFF
            chars[i * 2] = hex[v ushr 4]
            chars[i * 2 + 1] = hex[v and 0x0F]
        }
        return String(chars)
    }

    /**
     * Builds a minimal wire-valid REAPI v2 `Action` (`salt = "gradle-cache-v1:<key>"`, field 9)
     * and returns both its serialized bytes and exact SHA-256 [Digest] so strict servers can also
     * store the Action blob in CAS under the same digest.
     */
    fun actionIdentity(gradleKey: String): ActionIdentity {
        val saltBytes = (ACTION_SALT_PREFIX + gradleKey).toByteArray(Charsets.UTF_8)
        val actionBytes = encode { out ->
            out.writeByteArray(9, saltBytes)
        }
        return ActionIdentity(
            actionBytes = actionBytes,
            digest = Digest(sha256Hex(actionBytes), actionBytes.size.toLong()),
        )
    }

    fun encodeDigest(digest: Digest): ByteArray = encode { out ->
        if (digest.hash.isNotEmpty()) out.writeString(1, digest.hash)
        if (digest.sizeBytes != 0L) out.writeInt64(2, digest.sizeBytes)
    }

    fun decodeDigest(bytes: ByteArray): Digest {
        var hash = ""
        var size = 0L
        val input = CodedInputStream.newInstance(bytes)
        while (!input.isAtEnd) {
            val tag = input.readTag()
            when (WireFormat.getTagFieldNumber(tag)) {
                1 -> hash = input.readString()
                2 -> size = input.readInt64()
                else -> input.skipField(tag)
            }
        }
        return Digest(hash, size)
    }

    fun encodeActionResult(outputPath: String, blobDigest: Digest): ByteArray {
        val digestBytes = encodeDigest(blobDigest)
        val outputFileBytes = encode { out ->
            out.writeString(1, outputPath)
            out.writeByteArray(2, digestBytes)
        }
        return encode { out ->
            out.writeByteArray(2, outputFileBytes)
        }
    }

    fun decodeActionResult(bytes: ByteArray): ActionResult {
        val files = mutableListOf<OutputFile>()
        val input = CodedInputStream.newInstance(bytes)
        while (!input.isAtEnd) {
            val tag = input.readTag()
            when (WireFormat.getTagFieldNumber(tag)) {
                2 -> decodeOutputFile(input.readByteArray())?.let(files::add)
                else -> input.skipField(tag)
            }
        }
        return ActionResult(files)
    }

    fun encodeGetActionResultRequest(instanceName: String, actionDigest: Digest): ByteArray {
        val digestBytes = encodeDigest(actionDigest)
        return encode { out ->
            if (instanceName.isNotEmpty()) out.writeString(1, instanceName)
            out.writeByteArray(2, digestBytes)
        }
    }

    fun encodeUpdateActionResultRequest(
        instanceName: String,
        actionDigest: Digest,
        actionResultBytes: ByteArray,
    ): ByteArray {
        val digestBytes = encodeDigest(actionDigest)
        return encode { out ->
            if (instanceName.isNotEmpty()) out.writeString(1, instanceName)
            out.writeByteArray(2, digestBytes)
            out.writeByteArray(3, actionResultBytes)
        }
    }

    fun encodeFindMissingBlobsRequest(instanceName: String, digests: List<Digest>): ByteArray =
        encode { out ->
            if (instanceName.isNotEmpty()) out.writeString(1, instanceName)
            for (digest in digests) {
                out.writeByteArray(2, encodeDigest(digest))
            }
        }

    fun decodeFindMissingBlobsResponse(bytes: ByteArray): List<Digest> {
        val missing = mutableListOf<Digest>()
        val input = CodedInputStream.newInstance(bytes)
        while (!input.isAtEnd) {
            val tag = input.readTag()
            when (WireFormat.getTagFieldNumber(tag)) {
                2 -> missing.add(decodeDigest(input.readByteArray()))
                else -> input.skipField(tag)
            }
        }
        return missing
    }

    fun encodeReadRequest(resourceName: String): ByteArray = encode { out ->
        out.writeString(1, resourceName)
    }

    fun decodeReadResponse(bytes: ByteArray): ByteArray {
        var data = ByteArray(0)
        val input = CodedInputStream.newInstance(bytes)
        while (!input.isAtEnd) {
            val tag = input.readTag()
            when (WireFormat.getTagFieldNumber(tag)) {
                10 -> data = input.readByteArray()
                else -> input.skipField(tag)
            }
        }
        return data
    }

    fun encodeWriteRequest(
        resourceName: String,
        writeOffset: Long,
        finishWrite: Boolean,
        data: ByteArray,
        offset: Int,
        length: Int,
    ): ByteArray = encode { out ->
        if (resourceName.isNotEmpty()) out.writeString(1, resourceName)
        if (writeOffset != 0L) out.writeInt64(2, writeOffset)
        if (finishWrite) out.writeBool(3, true)
        if (length > 0) out.writeByteArray(10, data, offset, length)
    }

    fun decodeWriteResponse(bytes: ByteArray): Long {
        var committedSize = 0L
        val input = CodedInputStream.newInstance(bytes)
        while (!input.isAtEnd) {
            val tag = input.readTag()
            when (WireFormat.getTagFieldNumber(tag)) {
                1 -> committedSize = input.readInt64()
                else -> input.skipField(tag)
            }
        }
        return committedSize
    }

    private fun decodeOutputFile(bytes: ByteArray): OutputFile? {
        var path = ""
        var digest: Digest? = null
        val input = CodedInputStream.newInstance(bytes)
        while (!input.isAtEnd) {
            val tag = input.readTag()
            when (WireFormat.getTagFieldNumber(tag)) {
                1 -> path = input.readString()
                2 -> digest = decodeDigest(input.readByteArray())
                else -> input.skipField(tag)
            }
        }
        return digest?.let { OutputFile(path, it) }
    }

    private inline fun encode(block: (CodedOutputStream) -> Unit): ByteArray {
        val baos = ByteArrayOutputStream()
        val out = CodedOutputStream.newInstance(baos)
        block(out)
        out.flush()
        return baos.toByteArray()
    }
}
