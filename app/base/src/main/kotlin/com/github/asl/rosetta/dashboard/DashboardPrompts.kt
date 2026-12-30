package com.github.asl.rosetta.dashboard

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.FileUtils
import android.util.Log
import android.webkit.CookieManager
import android.webkit.DownloadListener
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.MimeTypeMap
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContract
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.net.toUri
import androidx.fragment.app.Fragment
import androidx.lifecycle.lifecycleScope
import com.github.asl.rosetta.R
import dagger.hilt.android.scopes.FragmentScoped
import java.io.IOException
import java.io.OutputStream
import java.util.Locale
import java.util.concurrent.TimeUnit
import javax.inject.Inject
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request

/** Native pickers for the page: file inputs, and save-as for downloads. */
@FragmentScoped
class DashboardPrompts @Inject constructor(
    private val fragment: Fragment,
    private val host: DashboardHost,
    baseHttpClient: OkHttpClient,
) : WebChromeClient(),
    DownloadListener {
    private val httpClient = baseHttpClient.newBuilder()
        .connectTimeout(DOWNLOAD_CONNECT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        // Streaming archives and backup exports may run for minutes without a fixed read deadline.
        .readTimeout(0L, TimeUnit.MILLISECONDS)
        .build()

    /** A download waiting for the user to pick where it goes. */
    private class Download(val name: String, val write: (OutputStream) -> Unit)

    /** SAF document creator inferring the MIME type from the suggested filename. */
    internal class CreateTypedDocument : ActivityResultContract<String, Uri?>() {
        override fun createIntent(context: Context, input: String): Intent =
            Intent(Intent.ACTION_CREATE_DOCUMENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                .setType(inferDownloadMimeType(input))
                .putExtra(Intent.EXTRA_TITLE, input)

        override fun parseResult(resultCode: Int, intent: Intent?): Uri? =
            if (resultCode == Activity.RESULT_OK) intent?.data else null
    }

    private var files: ValueCallback<Array<Uri>>? = null
    private var download: Download? = null
    private var pendingDocumentPick: CompletableDeferred<Uri?>? = null

    private val openDocument =
        fragment.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            answerFiles(listOfNotNull(uri))
        }
    private val openDocuments =
        fragment.registerForActivityResult(
            ActivityResultContracts.OpenMultipleDocuments(),
        ) { uris ->
            answerFiles(uris)
        }
    private val pickDocumentLauncher =
        fragment.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            val pending = pendingDocumentPick ?: return@registerForActivityResult
            pendingDocumentPick = null
            pending.complete(uri)
        }
    private val createDocument =
        fragment.registerForActivityResult(CreateTypedDocument()) { uri -> write(uri) }

    override fun onJsPrompt(
        view: WebView?,
        url: String?,
        message: String?,
        defaultValue: String?,
        result: JsPromptResult?,
    ): Boolean {
        Log.w(TAG, "Suppressed native JS prompt: $message")
        result?.cancel()
        return true
    }

    override fun onJsBeforeUnload(
        view: WebView?,
        url: String?,
        message: String?,
        result: JsResult?,
    ): Boolean {
        result?.confirm()
        return true
    }

    override fun onShowFileChooser(
        webView: WebView,
        filePathCallback: ValueCallback<Array<Uri>>,
        fileChooserParams: FileChooserParams,
    ): Boolean {
        answerFiles(emptyList())
        files = filePathCallback
        val types = fileChooserParams.acceptTypes.filter(String::isNotEmpty).map { token ->
            if (token.startsWith('.')) {
                MimeTypeMap.getSingleton().getMimeTypeFromExtension(token.drop(1).lowercase())
            } else {
                token
            }
        }
        val filter = types.filterNotNull().takeIf { it.isNotEmpty() && it.size == types.size }
            ?: listOf("*/*")
        try {
            if (fileChooserParams.mode == FileChooserParams.MODE_OPEN_MULTIPLE) {
                openDocuments.launch(filter.toTypedArray())
            } else {
                openDocument.launch(filter.toTypedArray())
            }
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "No activity can handle file chooser", error)
            answerFiles(emptyList())
        }
        return true
    }

    /** Downloads, such as volume backups, are fetched with the session cookie and saved. */
    override fun onDownloadStart(
        url: String,
        userAgent: String,
        contentDisposition: String,
        mimetype: String,
        contentLength: Long,
    ) {
        val parsed = url.toUri()
        if (parsed.scheme != "http" && parsed.scheme != "https") {
            Log.w(TAG, "Ignoring non-HTTP download URL (scheme=${parsed.scheme})")
            return
        }
        val sameOrigin = host.isSameOrigin(parsed)
        save(fileName(contentDisposition, url)) { output ->
            val request = Request.Builder()
                .url(url)
                .get()
                .apply {
                    if (userAgent.isNotEmpty()) header("User-Agent", userAgent)
                    if (sameOrigin) {
                        CookieManager.getInstance().getCookie(url)?.let { header("Cookie", it) }
                    }
                }
                .build()
            httpClient.newCall(request).execute().use { response ->
                if (!response.isSuccessful) {
                    throw IOException("GET $url returned HTTP ${response.code}")
                }
                response.body.byteStream().use { FileUtils.copy(it, output) }
            }
        }
    }

    /** Saves a download whose bytes the page already holds, such as an exported report. */
    fun save(name: String, data: ByteArray) = save(name) { it.write(data) }

    /** Opens a standalone system document picker for dashboard gRPC services. */
    suspend fun pickDocument(mimeTypes: Array<String>): Uri? =
        withContext(Dispatchers.Main.immediate) {
            pendingDocumentPick?.complete(null)
            val deferred = CompletableDeferred<Uri?>()
            pendingDocumentPick = deferred
            try {
                try {
                    pickDocumentLauncher.launch(mimeTypes)
                } catch (error: ActivityNotFoundException) {
                    Log.w(TAG, "No activity can handle document picker", error)
                    deferred.complete(null)
                }
                deferred.await()
            } finally {
                if (pendingDocumentPick === deferred) {
                    pendingDocumentPick = null
                }
            }
        }

    /** Cancels any open file chooser callback and pending document picker when detaching. */
    fun cancelPending() {
        answerFiles(emptyList())
        val pending = pendingDocumentPick ?: return
        pendingDocumentPick = null
        pending.complete(null)
    }

    private fun save(name: String, write: (OutputStream) -> Unit) {
        download = Download(name, write)
        try {
            createDocument.launch(name)
        } catch (error: ActivityNotFoundException) {
            download = null
            Log.e(TAG, "No activity can save $name", error)
            val context = fragment.context ?: return
            Toast.makeText(
                context,
                context.getString(R.string.download_failed, name),
                Toast.LENGTH_LONG,
            ).show()
        }
    }

    private fun answerFiles(uris: List<Uri>) {
        val callback = files ?: return
        files = null
        callback.onReceiveValue(uris.takeIf(List<Uri>::isNotEmpty)?.toTypedArray())
    }

    private fun write(target: Uri?) {
        val pending = download ?: return
        download = null
        if (target == null) return
        val appContext = fragment.context?.applicationContext ?: return
        fragment.lifecycleScope.launch(Dispatchers.IO) {
            try {
                val output = appContext.contentResolver.openOutputStream(target)
                    ?: throw IOException("No output stream for $target")
                output.use(pending.write)
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                Log.e(TAG, "Saving ${pending.name} to $target failed", error)
                withContext(Dispatchers.Main) {
                    Toast.makeText(
                        appContext,
                        appContext.getString(R.string.download_failed, pending.name),
                        Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }
    }

    private fun fileName(disposition: String, url: String): String =
        FILE_NAME.find(disposition)?.groupValues?.get(1)?.let(Uri::decode)
            ?: url.toUri().lastPathSegment
            ?: "download"

    internal companion object {
        const val TAG = "DashboardPrompts"
        const val DOWNLOAD_CONNECT_TIMEOUT_MS = 30_000L
        const val DEFAULT_DOWNLOAD_MIME = "application/octet-stream"
        val FILE_NAME = Regex("""filename\*?=(?:UTF-8'')?"?([^";]+)""", RegexOption.IGNORE_CASE)

        fun inferDownloadMimeType(fileName: String): String {
            val lower = fileName.trim().lowercase(Locale.ROOT)
            return when {
                lower.endsWith(".tar.gz") || lower.endsWith(".tgz") -> "application/gzip"
                lower.endsWith(".gz") -> "application/gzip"
                lower.endsWith(".tar") -> "application/x-tar"
                lower.endsWith(".zip") -> "application/zip"
                lower.endsWith(".json") -> "application/json"
                lower.endsWith(".csv") -> "text/csv"
                lower.endsWith(".yaml") || lower.endsWith(".yml") -> "application/yaml"
                lower.endsWith(".txt") || lower.endsWith(".log") -> "text/plain"
                lower.endsWith(".pprof") -> DEFAULT_DOWNLOAD_MIME
                else -> DEFAULT_DOWNLOAD_MIME
            }
        }
    }
}
