package com.github.rosetta.sys.core.parcel

import android.os.Parcel
import android.os.Parcelable
import com.google.protobuf.MessageLite
import com.google.protobuf.Parser

/** Carries raw Protobuf wire bytes across Binder without Java serialization or reflection. */
class Envelope<out T : MessageLite>(val bytes: ByteArray) : Parcelable {
    fun parse(parser: Parser<@UnsafeVariance T>): T = parser.parseFrom(bytes)

    override fun describeContents(): Int = 0

    override fun writeToParcel(dest: Parcel, flags: Int) {
        dest.writeByteArray(bytes)
    }

    companion object {
        fun <T : MessageLite> of(message: T): Envelope<T> = Envelope(message.toByteArray())

        fun <T : MessageLite> raw(bytes: ByteArray?): Envelope<T> = Envelope(bytes ?: ByteArray(0))

        // Envelope<Nothing> 在 Kotlin 里是任意 Envelope<X> 的子类型。
        @JvmField
        val CREATOR: Parcelable.Creator<Envelope<Nothing>> =
            object : Parcelable.Creator<Envelope<Nothing>> {
                override fun createFromParcel(source: Parcel): Envelope<Nothing> =
                    Envelope(source.createByteArray() ?: ByteArray(0))

                override fun newArray(size: Int): Array<Envelope<Nothing>?> = arrayOfNulls(size)
            }
    }
}
