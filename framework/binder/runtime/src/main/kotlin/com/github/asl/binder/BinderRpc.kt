package com.github.asl.binder

import android.os.BadParcelableException
import android.os.IBinder
import android.os.Parcel
import android.os.Parcelable
import androidx.core.os.ParcelCompat
import java.util.concurrent.ConcurrentHashMap

/** Shared wire constants, typed Parcel codecs, exception mapping, and [IBinder] extraction. */
object BinderRpc {
    const val TX_CANCEL: Int = IBinder.FIRST_CALL_TRANSACTION

    // Referenced by KSP-generated BinderRpc stubs (const val is inlined in bytecode).
    @Suppress("unused")
    const val TX_FIRST_METHOD: Int = IBinder.FIRST_CALL_TRANSACTION + 1

    const val STATUS_OK: Int = 0
    const val STATUS_ERROR: Int = 1

    private const val ERR_ILLEGAL_ARGUMENT = 1
    private const val ERR_ILLEGAL_STATE = 2
    private const val ERR_SECURITY = 3
    private const val ERR_UNSUPPORTED = 4
    private const val ERR_NULL_POINTER = 5
    private const val ERR_BAD_PARCELABLE = 6
    private const val ERR_NO_SUCH_ELEMENT = 7
    private const val ERR_INDEX_OUT_OF_BOUNDS = 8
    private const val ERR_UNKNOWN = 99

    private val creators = ConcurrentHashMap<Class<*>, Parcelable.Creator<*>>()

    fun binderOf(service: Any): IBinder = (service as? BinderProxy)?.binder
        ?: error(
            "${service::class.java.name} is not a BinderProxy; wrap it with <Service>Binder.asBinder",
        )

    fun binderOrNull(service: Any?): IBinder? = (service as? BinderProxy)?.binder

    fun writeError(parcel: Parcel, error: Throwable) {
        parcel.writeInt(STATUS_ERROR)
        val kind = when (error) {
            is IllegalArgumentException -> ERR_ILLEGAL_ARGUMENT
            is IllegalStateException -> ERR_ILLEGAL_STATE
            is SecurityException -> ERR_SECURITY
            is UnsupportedOperationException -> ERR_UNSUPPORTED
            is NullPointerException -> ERR_NULL_POINTER
            is BadParcelableException -> ERR_BAD_PARCELABLE
            is NoSuchElementException -> ERR_NO_SUCH_ELEMENT
            is IndexOutOfBoundsException -> ERR_INDEX_OUT_OF_BOUNDS
            else -> ERR_UNKNOWN
        }
        parcel.writeInt(kind)
        val detail = if (kind == ERR_UNKNOWN) {
            val base = "[Remote: ${error.javaClass.name}] ${error.message.orEmpty()}"
            error.cause?.let { "$base (cause: ${it.javaClass.name}: ${it.message.orEmpty()})" }
                ?: base
        } else {
            error.message
        }
        parcel.writeString(detail)
    }

    fun readError(parcel: Parcel): Throwable {
        val kind = parcel.readInt()
        val message = parcel.readString()
        return when (kind) {
            ERR_ILLEGAL_ARGUMENT -> IllegalArgumentException(message)
            ERR_ILLEGAL_STATE -> IllegalStateException(message)
            ERR_SECURITY -> SecurityException(message)
            ERR_UNSUPPORTED -> UnsupportedOperationException(message)
            ERR_NULL_POINTER -> NullPointerException(message)
            ERR_BAD_PARCELABLE -> BadParcelableException(message)
            ERR_NO_SUCH_ELEMENT -> NoSuchElementException(message)
            ERR_INDEX_OUT_OF_BOUNDS -> IndexOutOfBoundsException(message)
            else -> IllegalStateException(message)
        }
    }

    fun <T : Parcelable> writeTyped(parcel: Parcel, value: T?, flags: Int) {
        if (value == null) {
            parcel.writeInt(0)
        } else {
            parcel.writeInt(1)
            value.writeToParcel(parcel, flags)
        }
    }

    fun <T : Parcelable> writeTypedNonNull(parcel: Parcel, value: T, flags: Int) {
        value.writeToParcel(parcel, flags)
    }

    fun <T : Parcelable> readTyped(parcel: Parcel, type: Class<T>): T? =
        if (parcel.readInt() == 0) null else readTypedNonNull(parcel, type)

    fun <T : Parcelable> readTypedNonNull(parcel: Parcel, type: Class<T>): T {
        val raw = creatorOf(type).createFromParcel(parcel)
        return requireNotNull(type.cast(raw)) {
            "CREATOR for ${type.name} returned null"
        }
    }

    fun <T : Parcelable> writePolymorphic(parcel: Parcel, value: T?, flags: Int) {
        parcel.writeParcelable(value, flags)
    }

    fun <T : Parcelable> readPolymorphic(parcel: Parcel, type: Class<T>): T? =
        ParcelCompat.readParcelable(parcel, type.classLoader, type)

    private fun creatorOf(type: Class<*>): Parcelable.Creator<*> =
        creators.computeIfAbsent(type) { cls ->
            val field = cls.getField("CREATOR")
            val creator = field.get(null) as? Parcelable.Creator<*>
            checkNotNull(creator) { "${cls.name}.CREATOR is not a Parcelable.Creator" }
        }
}
