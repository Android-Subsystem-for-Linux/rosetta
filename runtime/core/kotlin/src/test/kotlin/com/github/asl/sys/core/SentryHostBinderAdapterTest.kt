package com.github.asl.sys.core

import android.content.ContextWrapper
import android.os.IBinder
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeHost
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertTrue
import org.junit.Test

class SentryHostBinderAdapterTest {
    private class StubEmployeeHost : EmployeeHost {
        override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
            error("unexpected spawn")

        override suspend fun ensureSingleton(trade: TradeKey): SpawnedEmployee =
            error("unexpected ensureSingleton")

        override suspend fun stop(child: EmployeeId) = Unit

        override suspend fun exited(code: Int) = Unit

        override suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean =
            false

        override suspend fun releaseForegroundService(token: IBinder) = Unit
    }

    @Test
    fun openAssetFdHonorsPreCancellationBeforeBlockingIpc() = runBlocking {
        val context = ContextWrapper(null)
        val children = SentryChildBindings(context, this)
        val adapter = SentryHostBinderAdapter(
            context = context,
            host = StubEmployeeHost(),
            children = children,
            executorTrade = TradeKey("executor"),
            onExit = {},
            onBossLost = {},
        )
        try {
            var caught: Throwable? = null
            val job = launch(Dispatchers.IO) {
                cancel("already canceled")
                caught = runCatching { adapter.openAssetFD("mnt.erofs") }.exceptionOrNull()
            }
            job.join()
            assertTrue(
                "expected CancellationException, got $caught",
                caught is CancellationException,
            )
        } finally {
            adapter.close()
            withContext(NonCancellable) { children.close() }
        }
    }
}
