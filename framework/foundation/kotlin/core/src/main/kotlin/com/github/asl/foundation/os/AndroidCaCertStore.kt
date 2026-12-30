package com.github.asl.foundation.os

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.security.KeyChain
import android.util.Log
import androidx.core.content.ContextCompat
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.X509Certificate
import java.util.Base64
import java.util.TreeSet
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * 读取 Android `AndroidCAStore`（同时涵盖系统与用户 CA 根证书并自动排除系统设置中已停用的系统 CA），
 * 输出去重且确定性排序的 RFC 7468 纯 LF PEM 证书束，并监听
 * [KeyChain.ACTION_TRUST_STORE_CHANGED] 广播推送变更。
 */
class AndroidCaCertStore internal constructor(
    private val certLoader: () -> List<ByteArray>,
    private val registrar: ((() -> Unit) -> AutoCloseable),
) {
    constructor() : this(
        certLoader = ::loadAndroidCaStoreCertificates,
        registrar = ::registerTrustStoreReceiver,
    )

    fun loadPemBundle(): ByteArray = encodePemBundle(certLoader())

    /**
     * 先注册信任库变更广播再加载首包，确保首包读取窗口内发生的变更不会丢失；
     * 首包加载失败或协程取消时立即注销广播并释放资源。
     */
    suspend fun open(): Session {
        val updates = Channel<Unit>(Channel.CONFLATED)
        val registration = registrar { updates.trySend(Unit) }
        val initialPem = try {
            withContext(Dispatchers.IO) { loadPemBundle() }
        } catch (error: Throwable) {
            updates.close()
            runCatching { registration.close() }.onFailure {}
            throw error
        }
        return Session(
            initialPem = initialPem,
            updates = updates,
            registration = registration,
            reloadPem = ::loadPemBundle,
        )
    }

    class Session internal constructor(
        val initialPem: ByteArray,
        private val updates: Channel<Unit>,
        private val registration: AutoCloseable,
        private val reloadPem: () -> ByteArray,
    ) : AutoCloseable {
        private val lock = Any()
        private val initialSha256 = sha256(initialPem)
        private var started = false
        private var closed = false
        private var observeJob: Job? = null

        fun startObserving(scope: CoroutineScope, onUpdated: suspend (ByteArray) -> Unit) {
            synchronized(lock) {
                if (closed || started) return
                started = true
                var lastPublishedSha256 = initialSha256
                observeJob = scope.launch(Dispatchers.IO) {
                    while (updates.receiveCatching().isSuccess) {
                        val nextPem = try {
                            reloadPem()
                        } catch (cancel: CancellationException) {
                            throw cancel
                        } catch (error: Throwable) {
                            Log.w(TAG, "重新读取 AndroidCAStore 失败，保留当前证书束", error)
                            continue
                        }
                        val nextSha256 = sha256(nextPem)
                        if (nextSha256.contentEquals(lastPublishedSha256)) continue
                        try {
                            onUpdated(nextPem)
                            lastPublishedSha256 = nextSha256
                        } catch (cancel: CancellationException) {
                            throw cancel
                        } catch (error: Throwable) {
                            Log.w(TAG, "下发更新后的 CA 证书束失败，保留上次已生效版本", error)
                        }
                    }
                }
            }
        }

        override fun close() {
            val job: Job?
            synchronized(lock) {
                if (closed) return
                closed = true
                job = observeJob
                observeJob = null
            }
            updates.close()
            job?.cancel()
            runCatching { registration.close() }.onFailure {}
        }
    }

    companion object {
        private const val TAG = "AndroidCaCertStore"
        private const val ANDROID_CA_STORE = "AndroidCAStore"
        private val PEM_BASE64 = Base64.getMimeEncoder(64, byteArrayOf('\n'.code.toByte()))

        private fun loadAndroidCaStoreCertificates(): List<ByteArray> {
            val keyStore = KeyStore.getInstance(ANDROID_CA_STORE).apply { load(null, null) }
            val result = ArrayList<ByteArray>()
            val aliases = keyStore.aliases()
            while (aliases.hasMoreElements()) {
                val alias = aliases.nextElement()
                val encoded = try {
                    (keyStore.getCertificate(alias) as? X509Certificate)?.encoded
                } catch (error: GeneralSecurityException) {
                    Log.w(TAG, "跳过无法读取或编码的 CA 条目 $alias", error)
                    continue
                } catch (error: RuntimeException) {
                    Log.w(TAG, "跳过异常的 CA 条目 $alias", error)
                    continue
                }
                if (encoded != null && encoded.isNotEmpty()) result.add(encoded)
            }
            return result
        }

        internal fun encodePemBundle(derCerts: Iterable<ByteArray>): ByteArray {
            val uniqueBlocks = TreeSet<String>()
            for (der in derCerts) {
                if (der.isNotEmpty()) uniqueBlocks.add(PEM_BASE64.encodeToString(der))
            }
            check(uniqueBlocks.isNotEmpty()) { "AndroidCAStore 未包含任何有效的 X.509 根证书" }
            return buildString(uniqueBlocks.size * 1536) {
                for (body in uniqueBlocks) {
                    append("-----BEGIN CERTIFICATE-----\n")
                    append(body)
                    append("\n-----END CERTIFICATE-----\n")
                }
            }.toByteArray(Charsets.US_ASCII)
        }

        private fun registerTrustStoreReceiver(onChanged: () -> Unit): AutoCloseable {
            val app = ProcessContext.application
            val receiver = object : BroadcastReceiver() {
                override fun onReceive(context: Context?, intent: Intent?) {
                    if (intent?.action == KeyChain.ACTION_TRUST_STORE_CHANGED) {
                        onChanged()
                    }
                }
            }
            ContextCompat.registerReceiver(
                app,
                receiver,
                IntentFilter(KeyChain.ACTION_TRUST_STORE_CHANGED),
                null,
                QueuedWork.handler,
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
            val closed = AtomicBoolean(false)
            return AutoCloseable {
                if (closed.compareAndSet(false, true)) {
                    runCatching { app.unregisterReceiver(receiver) }.onFailure {}
                }
            }
        }

        private fun sha256(data: ByteArray): ByteArray =
            MessageDigest.getInstance("SHA-256").digest(data)
    }
}
