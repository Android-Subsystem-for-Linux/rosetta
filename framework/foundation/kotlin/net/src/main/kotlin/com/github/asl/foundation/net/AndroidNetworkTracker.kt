package com.github.asl.foundation.net

import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.os.QueuedWork

/**
 * 按 [NetworkBindSpec] 引用计数管理 Android `ConnectivityManager` 监听与主动拉起租约，
 * 供 `SentryService` 与 `EngineContainerHost` 共用。
 */
class AndroidNetworkTracker {
    private val lock = Any()
    private val entries = HashMap<NetworkBindSpec, SpecEntry>()

    private val connectivityManager: ConnectivityManager by lazy {
        ProcessContext.application.getSystemService(ConnectivityManager::class.java)
            ?: error("ConnectivityManager 不可用")
    }

    fun acquire(spec: NetworkBindSpec): NetworkBindingLease {
        val entry = synchronized(lock) {
            val existing = entries[spec]
            if (existing != null) {
                existing.refCount++
                existing
            } else {
                val created = SpecEntry(spec)
                val callback = registerCallback(spec, created.tracker)
                created.callback = callback
                entries[spec] = created
                created
            }
        }
        return NetworkBindingLease(entry.tracker.state) { release(spec, entry) }
    }

    private fun release(spec: NetworkBindSpec, entry: SpecEntry) {
        val callback = synchronized(lock) {
            if (entries[spec] !== entry) return
            entry.refCount--
            if (entry.refCount > 0) return
            entries.remove(spec)
            entry.callback
        }
        if (callback != null) {
            try {
                connectivityManager.unregisterNetworkCallback(callback)
            } catch (_: IllegalArgumentException) {
                // 回调已被系统清理时忽略重复注销。
            }
        }
    }

    private fun registerCallback(
        spec: NetworkBindSpec,
        tracker: NetworkCandidateTracker,
    ): ConnectivityManager.NetworkCallback {
        val request = buildNetworkRequest(spec)
        val callback = createCallback(spec, tracker)
        if (shouldRequestNetwork(spec)) {
            // 不使用带超时的 requestNetwork 重载，避免超时后永久停止监听网络恢复。
            connectivityManager.requestNetwork(request, callback, QueuedWork.handler)
        } else {
            connectivityManager.registerNetworkCallback(request, callback, QueuedWork.handler)
        }
        return callback
    }

    private class SpecEntry(spec: NetworkBindSpec) {
        val tracker = NetworkCandidateTracker(spec)
        var refCount: Int = 1
        var callback: ConnectivityManager.NetworkCallback? = null
    }

    private class NetworkMeta(
        var validated: Boolean = false,
        var interfaceNames: Set<String> = emptySet(),
        var hasLinkProps: Boolean = false,
    )

    companion object {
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
            tracker: NetworkCandidateTracker,
        ): ConnectivityManager.NetworkCallback {
            if (shouldRequestNetwork(spec)) {
                return createSingleNetworkCallback(tracker)
            }
            return createMultiNetworkCallback(spec is NetworkBindSpec.Interface, tracker)
        }

        // requestNetwork 仅跟踪单条最佳网络；系统切换网络时直接回调 onAvailable(newNet)
        // 而不对旧网络回调 onLost，因此必须替换活跃句柄并忽略旧网络残余事件。
        private fun createSingleNetworkCallback(
            tracker: NetworkCandidateTracker,
        ): ConnectivityManager.NetworkCallback {
            var activeHandle = 0L
            return object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    activeHandle = network.networkHandle
                    tracker.onUpdate(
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
                    tracker.onUpdate(
                        ObservedNetwork(handle, validated = validated),
                        replaceExisting = true,
                    )
                }

                override fun onLost(network: Network) {
                    val handle = network.networkHandle
                    if (handle != activeHandle) return
                    activeHandle = 0L
                    tracker.onLost(handle)
                }
            }
        }

        private fun createMultiNetworkCallback(
            requireLinkProps: Boolean,
            tracker: NetworkCandidateTracker,
        ): ConnectivityManager.NetworkCallback {
            val states = HashMap<Long, NetworkMeta>()
            return object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    val handle = network.networkHandle
                    val meta = states.getOrPut(handle) { NetworkMeta() }
                    if (!requireLinkProps) {
                        tracker.onUpdate(
                            ObservedNetwork(handle, meta.validated, meta.interfaceNames),
                        )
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
                        tracker.onUpdate(
                            ObservedNetwork(handle, meta.validated, meta.interfaceNames),
                        )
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
                    tracker.onUpdate(ObservedNetwork(handle, meta.validated, meta.interfaceNames))
                }

                override fun onLost(network: Network) {
                    val handle = network.networkHandle
                    states.remove(handle)
                    tracker.onLost(handle)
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
