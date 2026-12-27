package com.github.asl.foundation.io

import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.asl.foundation.bindings.StreamException
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.channels.ClosedChannelException
import java.nio.channels.spi.AbstractInterruptibleChannel

/**
 * Base class for interruptible NIO shared-memory byte channels ([SharedReadableChannel] and
 * [SharedWritableChannel]) backed by `libasl.foundation.jni.so`.
 *
 * Implements `android.view.Surface`-style [Parcelable] handoff: [writeToParcel] serializes only
 * protocol cursor state and two FDs (before first I/O or mid-stream when idle) and releases the
 * local handle when [Parcelable.PARCELABLE_WRITE_RETURN_VALUE] is set.
 */
sealed class SharedByteChannel(
    memory: ParcelFileDescriptor,
    control: ParcelFileDescriptor,
    private val stagingCapacity: Int,
) : AbstractInterruptibleChannel(),
    Parcelable {

    internal class ExportedParcel(
        val memoryFd: Int,
        val controlFd: Int,
        val writeState: (Parcel) -> Unit,
    )

    internal val lifecycleLock = Any()
    internal val ioLock = Any()
    private var pendingMemory: ParcelFileDescriptor? = memory
    private var pendingControl: ParcelFileDescriptor? = control
    private var attachedHandle: AutoCloseable? = null
    private var closed = false
    private var stagingBuffer: ByteBuffer? = null

    override fun describeContents(): Int = Parcelable.CONTENTS_FILE_DESCRIPTOR

    override fun writeToParcel(dest: Parcel, flags: Int) {
        val takeOwnership = (flags and Parcelable.PARCELABLE_WRITE_RETURN_VALUE) != 0
        var shouldCloseHandoff = false
        try {
            synchronized(lifecycleLock) {
                if (closed) throw IllegalStateException("Cannot parcel closed $channelLabel")
                val handle = attachedHandle
                if (handle == null) {
                    val mem = pendingMemory
                        ?: throw IllegalStateException("Cannot parcel closed $channelLabel")
                    val ctrl = pendingControl
                        ?: throw IllegalStateException("Cannot parcel closed $channelLabel")
                    writePendingStateLocked(dest)
                    mem.writeToParcel(dest, flags)
                    ctrl.writeToParcel(dest, flags)
                    if (takeOwnership) {
                        pendingMemory = null
                        pendingControl = null
                        closed = true
                        shouldCloseHandoff = true
                    } else {
                        onHandedOffLocked()
                    }
                } else {
                    val exported = exportForParcelOrThrow(handle, takeOwnership)
                    try {
                        writeAdoptedFds(dest, flags, takeOwnership, exported)
                        if (!takeOwnership) onHandedOffLocked()
                    } finally {
                        if (takeOwnership) {
                            attachedHandle = null
                            closed = true
                            shouldCloseHandoff = true
                            handle.close()
                        }
                    }
                }
            }
        } finally {
            if (shouldCloseHandoff) {
                close()
            }
        }
    }

    override fun implCloseChannel() {
        var mem: ParcelFileDescriptor? = null
        var ctrl: ParcelFileDescriptor? = null
        var handle: AutoCloseable? = null
        synchronized(lifecycleLock) {
            if (closed) return
            closed = true
            mem = pendingMemory.also { pendingMemory = null }
            ctrl = pendingControl.also { pendingControl = null }
            handle = attachedHandle.also { attachedHandle = null }
        }
        val active = handle
        if (active != null) {
            try {
                shutdownAttached(active)
            } catch (_: IllegalStateException) {
                // Concurrent close already destroyed the UniFFI handle.
            } finally {
                active.close()
            }
            return
        }
        ctrl?.let { control ->
            onClosePending(control)
            runQuietly { control.close() }
        }
        mem?.let { runQuietly { it.close() } }
    }

    internal abstract val channelLabel: String

    internal abstract fun openNativeLocked(memoryFd: Int, controlFd: Int): AutoCloseable

    internal abstract fun writePendingStateLocked(dest: Parcel)

    internal abstract fun exportAttachedLocked(
        handle: AutoCloseable,
        takeOwnership: Boolean,
    ): ExportedParcel

    internal abstract fun shutdownAttached(handle: AutoCloseable)

    internal open fun onActiveIoLocked() {}

    internal open fun onHandedOffLocked() {}

    internal open fun onClosePending(control: ParcelFileDescriptor) {}

    internal fun isLifecycleClosedLocked(): Boolean = closed

    internal fun pendingControlLocked(): ParcelFileDescriptor? = pendingControl

    internal fun stagingDirectBuffer(): ByteBuffer =
        stagingBuffer ?: ByteBuffer.allocateDirect(stagingCapacity).also { stagingBuffer = it }

    internal fun ensureAttachedHandle(): AutoCloseable = synchronized(lifecycleLock) {
        if (!isOpen || closed) throw ClosedChannelException()
        attachedHandle?.let {
            onActiveIoLocked()
            return it
        }
        val mem = pendingMemory ?: throw ClosedChannelException()
        val ctrl = pendingControl ?: throw ClosedChannelException()
        val memFd = mem.detachFd()
        val ctrlFd = try {
            ctrl.detachFd()
        } catch (t: Throwable) {
            runQuietly { ParcelFileDescriptor.adoptFd(memFd).close() }
            throw t
        }
        pendingMemory = null
        pendingControl = null
        val native = try {
            openNativeLocked(memFd, ctrlFd)
        } catch (e: StreamException) {
            closed = true
            throw SharedByteChannels.toIoException(e)
        } catch (t: Throwable) {
            closed = true
            if (t is LinkageError) {
                // Rust entry was never reached, so detached FDs remain unowned.
                runQuietly { ParcelFileDescriptor.adoptFd(memFd).close() }
                runQuietly { ParcelFileDescriptor.adoptFd(ctrlFd).close() }
            }
            throw t
        }
        attachedHandle = native
        onActiveIoLocked()
        native
    }

    @Throws(IOException::class)
    internal fun <T> runInterruptibleIo(closedFallback: T, block: () -> T): T {
        var completed = false
        try {
            begin()
            val result = block()
            completed = true
            return result
        } catch (e: StreamException.Closed) {
            if (!isOpen) {
                // Let AbstractInterruptibleChannel.end(false) raise ClosedByInterruptException
                // or AsynchronousCloseException.
                return closedFallback
            }
            throw ClosedChannelException().apply { initCause(e) }
        } catch (e: IllegalStateException) {
            if (!isOpen) {
                // Concurrent close() destroyed the UniFFI handle before FFI entry; let end(false)
                // raise ClosedByInterruptException or AsynchronousCloseException.
                return closedFallback
            }
            throw e
        } catch (e: StreamException) {
            completed = true
            throw SharedByteChannels.toIoException(e)
        } finally {
            end(completed)
        }
    }

    private fun exportForParcelOrThrow(
        handle: AutoCloseable,
        takeOwnership: Boolean,
    ): ExportedParcel = try {
        exportAttachedLocked(handle, takeOwnership)
    } catch (e: StreamException.Busy) {
        throw IllegalStateException("Cannot parcel $channelLabel during active I/O", e)
    } catch (e: StreamException.Closed) {
        throw IllegalStateException("Cannot parcel closed $channelLabel", e)
    } catch (e: StreamException) {
        throw IllegalStateException("Failed to export $channelLabel for parcel", e)
    }

    private fun writeAdoptedFds(
        dest: Parcel,
        flags: Int,
        takeOwnership: Boolean,
        exported: ExportedParcel,
    ) {
        val memPfd = ParcelFileDescriptor.adoptFd(exported.memoryFd)
        val ctrlPfd = ParcelFileDescriptor.adoptFd(exported.controlFd)
        var wroteMem = false
        var wroteCtrl = false
        try {
            exported.writeState(dest)
            memPfd.writeToParcel(dest, flags)
            wroteMem = true
            ctrlPfd.writeToParcel(dest, flags)
            wroteCtrl = true
        } finally {
            // On flags=0, Rust returned fresh dup'd FDs solely for this Parcel write; close them
            // after writing. On PARCELABLE_WRITE_RETURN_VALUE, writeToParcel closes each PFD it
            // succeeded in writing.
            if (!takeOwnership || !wroteMem) runQuietly { memPfd.close() }
            if (!takeOwnership || !wroteCtrl) runQuietly { ctrlPfd.close() }
        }
    }
}
