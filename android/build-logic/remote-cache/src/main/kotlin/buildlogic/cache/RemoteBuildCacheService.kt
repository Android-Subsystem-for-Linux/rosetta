package buildlogic.cache

import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.OutputStream
import java.nio.file.Files
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import org.gradle.api.logging.Logger
import org.gradle.api.logging.Logging
import org.gradle.caching.BuildCacheEntryReader
import org.gradle.caching.BuildCacheEntryWriter
import org.gradle.caching.BuildCacheKey
import org.gradle.caching.BuildCacheService

/**
 * Thread-safe Gradle [BuildCacheService] delegating to [RemoteCacheClient] with streaming temp-file
 * staging, SHA-256 verification, entry size caps, graceful failure absorption, and a single
 * lifecycle summary logged on [close].
 */
class RemoteBuildCacheService(
    private val client: RemoteCacheClient,
    private val endpoint: String,
    private val maxEntrySizeBytes: Long,
    private val logger: Logger = Logging.getLogger(RemoteBuildCacheService::class.java),
) : BuildCacheService {
    private val hits = AtomicInteger(0)
    private val misses = AtomicInteger(0)
    private val stores = AtomicInteger(0)
    private val errors = AtomicInteger(0)
    private val skippedOversize = AtomicInteger(0)
    private val consecutiveErrors = AtomicInteger(0)
    private val disabled = AtomicBoolean(false)
    private val loggedError = AtomicBoolean(false)

    override fun load(key: BuildCacheKey, reader: BuildCacheEntryReader): Boolean {
        if (disabled.get()) return false
        val tmpPath = Files.createTempFile("gradle-remote-load-", ".tgz")
        val tmpFile = tmpPath.toFile()
        try {
            val found = try {
                client.fetch(key.hashCode, maxEntrySizeBytes, tmpFile)
            } catch (e: Exception) {
                if (e is InterruptedException) Thread.currentThread().interrupt()
                handleRemoteError("load", key.hashCode, e)
                return false
            }
            consecutiveErrors.set(0)
            if (!found) {
                misses.incrementAndGet()
                return false
            }
            BufferedInputStream(FileInputStream(tmpFile)).use { input ->
                reader.readFrom(input)
            }
            hits.incrementAndGet()
            return true
        } finally {
            Files.deleteIfExists(tmpPath)
        }
    }

    override fun store(key: BuildCacheKey, writer: BuildCacheEntryWriter) {
        if (disabled.get()) return
        if (writer.size > maxEntrySizeBytes) {
            skippedOversize.incrementAndGet()
            return
        }
        val tmpPath = Files.createTempFile("gradle-remote-store-", ".tgz")
        val tmpFile = tmpPath.toFile()
        try {
            val digest = writeStagedEntry(writer, tmpFile)
            if (digest == null) {
                skippedOversize.incrementAndGet()
                return
            }
            client.store(key.hashCode, tmpFile, digest)
            consecutiveErrors.set(0)
            stores.incrementAndGet()
        } catch (e: Exception) {
            if (e is InterruptedException) Thread.currentThread().interrupt()
            handleRemoteError("store", key.hashCode, e)
        } finally {
            Files.deleteIfExists(tmpPath)
        }
    }

    override fun close() {
        try {
            client.close()
        } catch (e: Exception) {
            logger.debug("remote-cache: error closing client", e)
        }
        val h = hits.get()
        val m = misses.get()
        val s = stores.get()
        val err = errors.get()
        val skipped = skippedOversize.get()
        if (h > 0 || m > 0 || s > 0 || err > 0 || skipped > 0) {
            val statusSuffix = if (disabled.get()) " (disabled after errors)" else ""
            logger.lifecycle(
                "remote-cache ({}, {}): hits={}, misses={}, stores={}, skippedOversize={}, errors={}{}",
                client.protocolName,
                endpoint,
                h,
                m,
                s,
                skipped,
                err,
                statusSuffix,
            )
        }
    }

    private fun writeStagedEntry(writer: BuildCacheEntryWriter, dest: File): ReapiWire.Digest? {
        val md = MessageDigest.getInstance("SHA-256")
        var size = 0L
        var exceeded = false
        BufferedOutputStream(FileOutputStream(dest)).use { fileOut ->
            val bounded = object : OutputStream() {
                override fun write(b: Int) {
                    if (exceeded) return
                    if (size + 1 > maxEntrySizeBytes) {
                        exceeded = true
                        return
                    }
                    md.update(b.toByte())
                    fileOut.write(b)
                    size += 1
                }

                override fun write(b: ByteArray, off: Int, len: Int) {
                    if (exceeded || len == 0) return
                    if (size + len > maxEntrySizeBytes) {
                        exceeded = true
                        return
                    }
                    md.update(b, off, len)
                    fileOut.write(b, off, len)
                    size += len
                }
            }
            writer.writeTo(bounded)
        }
        if (exceeded) return null
        return ReapiWire.Digest(ReapiWire.toHex(md.digest()), size)
    }

    private fun handleRemoteError(op: String, key: String, error: Throwable) {
        errors.incrementAndGet()
        val authFail = client.isAuthFailure(error)
        val streak = consecutiveErrors.incrementAndGet()
        val shouldDisable = authFail || streak >= MAX_CONSECUTIVE_ERRORS
        if (shouldDisable) {
            disabled.set(true)
        }
        if (loggedError.compareAndSet(false, true)) {
            val detail = error.message ?: error.javaClass.simpleName
            logger.warn(
                "remote-cache ({}): {} failed for key {} ({}); degrading gracefully{}",
                endpoint,
                op,
                key.take(12),
                detail,
                if (shouldDisable) " and disabling remote cache for this build" else "",
            )
        }
    }

    companion object {
        private const val MAX_CONSECUTIVE_ERRORS = 3
    }
}
