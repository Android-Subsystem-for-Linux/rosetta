package com.github.asl.process

import android.os.DeadObjectException
import android.os.IBinder
import android.os.RemoteException
import com.github.asl.binder.BinderServiceDescriptor
import com.github.asl.binder.annotations.BinderService
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.SpawnedEmployee
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withTimeout

/**
 * Top-level Employee process tree and cross-process endpoint entry point served by [BossService].
 */
@BinderService
interface Boss {
    suspend fun spawn(request: EmployeeRequest): SpawnedEmployee

    /** Returns the named Employee if present; [NamedEmployee.endpoint] is null when it is DEAD. */
    suspend fun find(name: String): NamedEmployee?

    suspend fun listEmployees(): List<EmployeeInfo>

    suspend fun stopEmployee(id: EmployeeId)

    suspend fun registerEndpoint(name: String, binder: IBinder)

    suspend fun unregisterEndpoint(name: String, binder: IBinder)

    suspend fun awaitEndpoint(name: String, timeoutMs: Long): IBinder?
}

private val DEFAULT_ENDPOINT_WAIT_TIMEOUT = 3.seconds
private val DEFAULT_ENDPOINT_CALL_TIMEOUT = 10.seconds
private const val MAX_ENDPOINT_CALL_ATTEMPTS = 2

/**
 * Awaits a live `@BinderService` endpoint published under [name], verifies its interface descriptor,
 * and invokes [block] with one retry if the contributor dies mid-call while a replacement exists.
 */
suspend fun <T : Any, R> Boss.invokeEndpoint(
    service: BinderServiceDescriptor<T>,
    name: String = service.descriptor,
    waitTimeout: Duration = DEFAULT_ENDPOINT_WAIT_TIMEOUT,
    callTimeout: Duration = DEFAULT_ENDPOINT_CALL_TIMEOUT,
    block: suspend (T) -> R,
): R {
    val initial = awaitEndpoint(name, waitTimeout.inWholeMilliseconds)
        ?: error("进程端点 $name 未注册（宿主进程未就绪或页面未打开）")
    var client = verifyEndpointClient(name, service, initial)
    var binder = initial
    repeat(MAX_ENDPOINT_CALL_ATTEMPTS) { attempt ->
        try {
            return withTimeout(callTimeout) { block(client) }
        } catch (_: TimeoutCancellationException) {
            currentCoroutineContext().ensureActive()
            error("进程端点 $name 调用超时（$callTimeout）")
        } catch (error: DeadObjectException) {
            if (attempt + 1 < MAX_ENDPOINT_CALL_ATTEMPTS) {
                runCatching { unregisterEndpoint(name, binder) }.onFailure {}
                val replacement = awaitEndpoint(name, 0L)
                if (replacement != null) {
                    client = verifyEndpointClient(name, service, replacement)
                    binder = replacement
                    return@repeat
                }
            }
            throw IllegalStateException("进程端点 $name 所在进程已退出", error)
        }
    }
    error("进程端点 $name 调用失败")
}

private fun <T : Any> verifyEndpointClient(
    name: String,
    service: BinderServiceDescriptor<T>,
    binder: IBinder,
): T {
    val descriptor = try {
        binder.interfaceDescriptor
    } catch (error: RemoteException) {
        throw IllegalStateException("进程端点 $name 所在进程已退出", error)
    }
    check(descriptor == service.descriptor) {
        "端点 $name 接口不匹配: 期望 ${service.descriptor}，实际 $descriptor"
    }
    return service.asClient(binder)
}
