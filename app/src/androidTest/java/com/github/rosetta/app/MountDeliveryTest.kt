package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.system.Os
import android.system.OsConstants
import androidx.core.os.ParcelCompat
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.LocalMountDelivery
import com.github.rosetta.proto.hosted.MountBatchMetadata
import com.github.rosetta.proto.hosted.MountBatchRequest
import com.github.rosetta.proto.hosted.MountMetadata
import com.github.rosetta.proto.hosted.MountSource
import com.github.rosetta.workers.GoferRole
import com.github.rosetta.workers.RoleFactoryRegistry
import com.github.rosetta.workers.RosettaDatabase
import com.github.rosetta.workers.WorkerManager
import com.github.rosetta.workers.parcel.MountDelivery
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch
import com.google.protobuf.InvalidProtocolBufferException
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class MountDeliveryTest {
    @Test
    fun truncatedLocalMetadataRetainsDescriptorsForCleanup() {
        val metadata = MountBatchMetadata.newBuilder()
            .addMounts(MountMetadata.newBuilder().setIsFile(true))
            .build()
        val descriptors = listOf(100, 200)
        val encoded = LocalMountDelivery.newBuilder()
            .addAllLocalFd(descriptors)
            .setMetadata(metadata)
            .build().toByteArray()
        val error = assertThrows(InvalidProtocolBufferException::class.java) {
            LocalMountDelivery.parseFrom(encoded.copyOf(encoded.size - 1))
        }
        val partial = error.unfinishedMessage as LocalMountDelivery
        assertEquals(descriptors, partial.localFdList)
    }

    @Test
    fun parcelPreservesTypedMetadataAndOwnsReceivedDescriptor() {
        val metadata = MountBatchMetadata.newBuilder()
            .addMounts(MountMetadata.newBuilder().setIsFile(true))
            .build()
        val pipe = ParcelFileDescriptor.createPipe()
        pipe[0].use { input ->
            pipe[1].use { output ->
                val original = MountDelivery(metadata, arrayOf(input))
                val parcel = Parcel.obtain()
                val received = try {
                    parcel.writeParcelable(original, 0)
                    parcel.setDataPosition(0)
                    requireNotNull(
                        ParcelCompat.readParcelable(
                            parcel,
                            MountDelivery::class.java.classLoader,
                            MountDelivery::class.java,
                        ),
                    )
                } finally {
                    parcel.recycle()
                }
                received.descriptors.single().use { descriptor ->
                    assertEquals(metadata, received.metadata)
                    assertEquals(Parcelable.CONTENTS_FILE_DESCRIPTOR, received.describeContents())
                    input.close()
                    val data = byteArrayOf(0, 1, 127, -1)
                    ParcelFileDescriptor.AutoCloseOutputStream(output).use { it.write(data) }
                    ParcelFileDescriptor.AutoCloseInputStream(descriptor).use {
                        assertArrayEquals(data, it.readBytes())
                    }
                }
            }
        }
    }

    @Test
    fun goferBinderReturnsTypedMetadataAndLiveDescriptor() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "mount-delivery-${UUID.randomUUID()}").apply { mkdirs() }
        val database = RosettaDatabase.open(DatabaseContext(app, directory))
        val manager = WorkerManager(app, database.workerStore(), this)
        val factory = RoleFactoryRegistry.get(GoferRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            GoferRole.Arguments(WorkerId(UUID.randomUUID().toString())),
        )
        try {
            manager.reserve(launch)
            manager.connect(launch)
            manager.ready(launch.id)
            val request = MountBatchRequest.newBuilder()
                .addSources(
                    MountSource.newBuilder()
                        .setPath(directory.absolutePath)
                        .setHostUds("none")
                        .setHostFifo("none"),
                ).build().toByteArray()
            val delivery = manager.call(launch.id, factory) { it.attachMounts(request) }
            try {
                assertEquals(1, delivery.metadata.mountsCount)
                assertFalse(delivery.metadata.getMounts(0).isFile)
                val descriptor = delivery.descriptors.single()
                assertTrue(OsConstants.S_ISSOCK(Os.fstat(descriptor.fileDescriptor).st_mode))
            } finally {
                delivery.descriptors.forEach { it.close() }
            }
            manager.stop(launch.id)
            manager.awaitDeath(launch.id)
        } finally {
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    private class DatabaseContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDatabasePath(name: String): File = File(directory, name)
    }
}
