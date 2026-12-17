package com.github.asl.parcel.hosted

import android.os.Parcel
import android.os.Parcelable
import com.github.asl.proto.hosted.Rootfs
import java.util.Base64
import kotlinx.parcelize.Parceler
import kotlinx.parcelize.Parcelize
import kotlinx.parcelize.TypeParceler
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder

/** Launch arguments for a Sentry Employee; a rootfs without mounts uses the spec's root path. */
@Parcelize
@TypeParceler<Rootfs, SentryArguments.RootfsParceler>
@Serializable
data class SentryArguments(
    val containerId: String,
    val specJson: String,
    @Serializable(with = RootfsSerializer::class)
    val rootfs: Rootfs = Rootfs.getDefaultInstance(),
    /** The OCI bundle that `runsc state` reports; null for containers of the engine. */
    val bundlePath: String? = null,
) : Parcelable {
    /** Writes raw protobuf bytes into Parcel instead of Java Serializable reflection. */
    object RootfsParceler : Parceler<Rootfs> {
        override fun create(parcel: Parcel): Rootfs =
            Rootfs.parseFrom(parcel.createByteArray() ?: ByteArray(0))

        override fun Rootfs.write(parcel: Parcel, flags: Int) = parcel.writeByteArray(toByteArray())
    }

    /** Stores the protobuf encoding as Base64 in the persisted arguments. */
    object RootfsSerializer : KSerializer<Rootfs> {
        override val descriptor =
            PrimitiveSerialDescriptor("asl.hosted.Rootfs", PrimitiveKind.STRING)

        override fun serialize(encoder: Encoder, value: Rootfs) =
            encoder.encodeString(Base64.getEncoder().encodeToString(value.toByteArray()))

        override fun deserialize(decoder: Decoder): Rootfs =
            Rootfs.parseFrom(Base64.getDecoder().decode(decoder.decodeString()))
    }
}
