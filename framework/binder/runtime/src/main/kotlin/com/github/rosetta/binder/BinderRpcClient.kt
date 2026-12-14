package com.github.rosetta.binder

import android.os.IBinder
import android.os.Parcel
import android.os.RemoteException

/** Base class for KSP-generated client proxies of `@BinderService` interfaces. */
abstract class BinderRpcClient(
    final override val binder: IBinder,
    private val descriptor: String,
) : BinderProxy {
    protected suspend fun <T> callSuspend(
        txCode: Int,
        writeArgs: (Parcel) -> Unit,
        readResult: (Parcel) -> T,
    ): T = BinderReplyRouter.call(binder, descriptor, txCode, writeArgs, readResult)

    protected fun <T> callSync(
        txCode: Int,
        writeArgs: (Parcel) -> Unit,
        readResult: (Parcel) -> T,
    ): T {
        val data = Parcel.obtain()
        val reply = Parcel.obtain()
        try {
            data.writeInterfaceToken(descriptor)
            writeArgs(data)
            val ok = binder.transact(txCode, data, reply, 0)
            if (!ok) {
                throw RemoteException("Binder rejected sync tx=$txCode on $descriptor")
            }
            val status = reply.readInt()
            if (status == BinderRpc.STATUS_OK) {
                return readResult(reply)
            }
            throw BinderRpc.readError(reply)
        } finally {
            reply.recycle()
            data.recycle()
        }
    }

    protected fun callOneway(txCode: Int, writeArgs: (Parcel) -> Unit) {
        val data = Parcel.obtain()
        try {
            data.writeInterfaceToken(descriptor)
            writeArgs(data)
            val ok = binder.transact(txCode, data, null, IBinder.FLAG_ONEWAY)
            if (!ok) {
                throw RemoteException("Binder rejected oneway tx=$txCode on $descriptor")
            }
        } finally {
            data.recycle()
        }
    }

    override fun equals(other: Any?): Boolean =
        other is BinderRpcClient && descriptor == other.descriptor && binder == other.binder

    override fun hashCode(): Int = 31 * descriptor.hashCode() + binder.hashCode()
}
