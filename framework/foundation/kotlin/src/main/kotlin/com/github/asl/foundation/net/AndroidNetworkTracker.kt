package com.github.asl.foundation.net

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import com.github.asl.foundation.os.QueuedWork
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * 按 [NetworkBindSpec] 引用计数管理 Android `ConnectivityManager` 监听与主动拉起租约，
 * 供 `SentryRole` 与 `EngineContainerHost` 共用。
 */
class AndroidNetworkTracker internal constructor(private val registrar: NetworkRegistrar) {
    constructor(context: Context) : this(
        createConnectivityRegistrar(context.applicationContext),
    )

    internal data class ObservedNetwork(
        val handle: Long,
        val validated: Boolean = false,
        val interfaceNames: Set<String> = emptySet(),
    )

    internal interface NetworkObservationSink {
        fun onUpdate(network: ObservedNetwork, replaceExisting: Boolean = false)

        fun onLost(handle: Long)
    }

    internal fun interface NetworkRegistration {
        fun unregister()
    }

    internal fun interface NetworkRegistrar {
        fun register(spec: NetworkBindSpec, sink: NetworkObservationSink): NetworkRegistration
    }

    private val lock = Any()
    private val entries = HashMap<NetworkBindSpec, SpecEntry>()

    fun acquire(spec: NetworkBindSpec): NetworkBindingLease {
        val entry = synchronized(lock) {
            val existing = entries[spec]
            if (existing != null) {
                existing.refCount++
                existing
            } else {
                val created = SpecEntry(spec)
                created.registration = registrar.register(spec, created)
                entries[spec] = created
                created
            }
        }
        return NetworkBindingLease(entry.state) { release(spec, entry) }
    }

    private fun release(spec: NetworkBindSpec, entry: SpecEntry) {
        val registration = synchronized(lock) {
            if (entries[spec] !== entry) return
            entry.refCount--
            if (entry.refCount > 0) return
            entries.remove(spec)
            entry.registration
        }
        registration?.unregister()
    }

    private class SpecEntry(private val spec: NetworkBindSpec) : NetworkObservationSink {
        private val stateFlow = MutableStateFlow<BoundNetworkState>(BoundNetworkState.Unavailable)
        val state: StateFlow<BoundNetworkState> = stateFlow.asStateFlow()

        var refCount: Int = 1
        var registration: NetworkRegistration? = null

        private val candidates = LinkedHashMap<Long, ObservedNetwork>()

        @Synchronized
        override fun onUpdate(network: ObservedNetwork, replaceExisting: Boolean) {
            if (replaceExisting) {
                candidates.clear()
            }
            if (matches(network)) {
                candidates[network.handle] = network
            } else {
                candidates.remove(network.handle)
            }
            recompute()
        }

        @Synchronized
        override fun onLost(handle: Long) {
            if (candidates.remove(handle) != null) {
                recompute()
            }
        }

        private fun matches(network: ObservedNetwork): Boolean = when (spec) {
            is NetworkBindSpec.Transport -> network.handle != 0L

            is NetworkBindSpec.Interface ->
                network.handle != 0L && spec.name in network.interfaceNames
        }

        private fun recompute() {
            val chosen = candidates.values.firstOrNull { it.validated }
                ?: candidates.values.firstOrNull()
            val next = if (chosen != null) {
                BoundNetworkState.Available(chosen.handle)
            } else {
                BoundNetworkState.Unavailable
            }
            if (stateFlow.value != next) {
                stateFlow.value = next
            }
        }
    }

    private class NetworkMeta(
        var validated: Boolean = false,
        var interfaceNames: Set<String> = emptySet(),
        var hasLinkProps: Boolean = false,
    )

    companion object {
        private fun createConnectivityRegistrar(context: Context): NetworkRegistrar {
            val cm = context.getSystemService(ConnectivityManager::class.java)
                ?: error("ConnectivityManager 不可用")
            return NetworkRegistrar { spec, sink ->
                val request = buildNetworkRequest(spec)
                val callback = createCallback(spec, sink)
                if (shouldRequestNetwork(spec)) {
                    // 不使用带超时的 requestNetwork 重载，避免超时后永久停止监听网络恢复。
                    cm.requestNetwork(request, callback, QueuedWork.handler)
                } else {
                    cm.registerNetworkCallback(request, callback, QueuedWork.handler)
                }
                NetworkRegistration {
                    try {
                        cm.unregisterNetworkCallback(callback)
                    } catch (_: IllegalArgumentException) {
                        // 回调已被系统清理时忽略重复注销。
                    }
                }
            }
        }

        private fun shouldRequestNetwork(spec: NetworkBindSpec): Boolean =
            spec is NetworkBindSpec.Transport && spec != NetworkBindSpec.Transport.VPN

        private fun buildNetworkRequest(spec: NetworkBindSpec): NetworkRequest = when (spec) {
            NetworkBindSpec.Transport.VPN -> NetworkRequest.Builder()
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .addTransportType(NetworkCapabilities.TRANSPORT_VPN)
                .build()

            is NetworkBindSpec.Transport -> NetworkRequest.Builder()
                .addTransportType(transportConstant(spec))
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()

            is NetworkBindSpec.Interface -> NetworkRequest.Builder()
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
        }

        private fun transportConstant(spec: NetworkBindSpec.Transport): Int = when (spec) {
            NetworkBindSpec.Transport.WIFI -> NetworkCapabilities.TRANSPORT_WIFI

            NetworkBindSpec.Transport.CELLULAR -> NetworkCapabilities.TRANSPORT_CELLULAR

            NetworkBindSpec.Transport.ETHERNET -> NetworkCapabilities.TRANSPORT_ETHERNET

            NetworkBindSpec.Transport.BLUETOOTH -> NetworkCapabilities.TRANSPORT_BLUETOOTH

            NetworkBindSpec.Transport.VPN -> NetworkCapabilities.TRANSPORT_VPN

            NetworkBindSpec.Transport.USB -> {
                if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
                    throw UnsupportedOperationException(
                        "${NetworkBindSpec.ANNOTATION_KEY}=${spec.annotationValue} " +
                            "需要 Android 12 (API 31) 及以上版本",
                    )
                }
                NetworkCapabilities.TRANSPORT_USB
            }
        }

        private fun createCallback(
            spec: NetworkBindSpec,
            sink: NetworkObservationSink,
        ): ConnectivityManager.NetworkCallback {
            if (shouldRequestNetwork(spec)) {
                return createSingleNetworkCallback(sink)
            }
            return createMultiNetworkCallback(spec is NetworkBindSpec.Interface, sink)
        }

        // requestNetwork 仅跟踪单条最佳网络；系统切换网络时直接回调 onAvailable(newNet)
        // 而不对旧网络回调 onLost，因此必须替换活跃句柄并忽略旧网络残余事件。
        private fun createSingleNetworkCallback(
            sink: NetworkObservationSink,
        ): ConnectivityManager.NetworkCallback {
            var activeHandle = 0L
            return object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    activeHandle = network.networkHandle
                    sink.onUpdate(
                        ObservedNetwork(activeHandle, validated = false),
                        replaceExisting = true,
                    )
                }

                override fun onCapabilitiesChanged(
                    network: Network,
                    networkCapabilities: NetworkCapabilities,
                ) {
                    val handle = network.networkHandle
                    if (handle != activeHandle) return
                    val validated = networkCapabilities.hasCapability(
                        NetworkCapabilities.NET_CAPABILITY_VALIDATED,
                    )
                    sink.onUpdate(
                        ObservedNetwork(handle, validated = validated),
                        replaceExisting = true,
                    )
                }

                override fun onLost(network: Network) {
                    val handle = network.networkHandle
                    if (handle != activeHandle) return
                    activeHandle = 0L
                    sink.onLost(handle)
                }
            }
        }

        private fun createMultiNetworkCallback(
            requireLinkProps: Boolean,
            sink: NetworkObservationSink,
        ): ConnectivityManager.NetworkCallback {
            val states = HashMap<Long, NetworkMeta>()
            return object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    val handle = network.networkHandle
                    val meta = states.getOrPut(handle) { NetworkMeta() }
                    if (!requireLinkProps) {
                        sink.onUpdate(ObservedNetwork(handle, meta.validated, meta.interfaceNames))
                    }
                }

                override fun onCapabilitiesChanged(
                    network: Network,
                    networkCapabilities: NetworkCapabilities,
                ) {
                    val handle = network.networkHandle
                    val meta = states.getOrPut(handle) { NetworkMeta() }
                    meta.validated = networkCapabilities.hasCapability(
                        NetworkCapabilities.NET_CAPABILITY_VALIDATED,
                    )
                    if (!requireLinkProps || meta.hasLinkProps) {
                        sink.onUpdate(ObservedNetwork(handle, meta.validated, meta.interfaceNames))
                    }
                }

                override fun onLinkPropertiesChanged(
                    network: Network,
                    linkProperties: LinkProperties,
                ) {
                    val handle = network.networkHandle
                    val meta = states.getOrPut(handle) { NetworkMeta() }
                    meta.interfaceNames = collectInterfaceNames(linkProperties)
                    meta.hasLinkProps = true
                    sink.onUpdate(ObservedNetwork(handle, meta.validated, meta.interfaceNames))
                }

                override fun onLost(network: Network) {
                    val handle = network.networkHandle
                    states.remove(handle)
                    sink.onLost(handle)
                }
            }
        }

        private fun collectInterfaceNames(linkProperties: LinkProperties): Set<String> {
            val names = LinkedHashSet<String>()
            linkProperties.interfaceName?.takeIf { it.isNotEmpty() }?.let(names::add)
            for (route in linkProperties.routes) {
                route.`interface`?.takeIf { it.isNotEmpty() }?.let(names::add)
            }
            return names
        }
    }
}
