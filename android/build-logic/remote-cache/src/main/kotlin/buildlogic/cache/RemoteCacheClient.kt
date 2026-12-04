package buildlogic.cache

import java.io.File

/** Transport abstraction for remote build cache backends (gRPC REAPI v2 and Bazel HTTP). */
interface RemoteCacheClient : AutoCloseable {
    val protocolName: String

    /**
     * Fetches and SHA-256-verifies the cached entry for [actionKey] into [sink].
     * Returns `true` on a verified hit, `false` on a cache miss or oversize entry.
     */
    fun fetch(actionKey: String, maxBytes: Long, sink: File): Boolean

    /** Stores [payload] with precomputed [blobDigest] under [actionKey]. */
    fun store(actionKey: String, payload: File, blobDigest: ReapiWire.Digest)

    /** Returns `true` when [error] indicates permanent auth/configuration failure that should disable remote calls. */
    fun isAuthFailure(error: Throwable): Boolean
}
