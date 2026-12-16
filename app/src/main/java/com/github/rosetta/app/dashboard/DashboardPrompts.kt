package com.github.rosetta.app.dashboard

import android.content.ActivityNotFoundException
import android.net.Uri
import android.os.FileUtils
import android.util.Log
import android.webkit.CookieManager
import android.webkit.DownloadListener
import android.webkit.MimeTypeMap
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.net.toUri
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.app.R
import com.github.rosetta.app.arcane.ArcaneBootstrap
import dagger.hilt.android.scopes.ActivityScoped
import java.io.IOException
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URL
import javax.inject.Inject
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Native pickers for the page: file inputs, and save-as for downloads. */
@ActivityScoped
class DashboardPrompts @Inject constructor(private val activity: ComponentActivity) :
    WebChromeClient(),
    DownloadListener {
    /** A download waiting for the user to pick where it goes. */
    private class Download(val name: String, val write: (OutputStream) -> Unit)

    private val arcaneOrigin = ArcaneBootstrap.ARCANE_ORIGIN.toUri()
    private var files: ValueCallback<Array<Uri>>? = null
    private var download: Download? = null

    private val openDocument =
        activity.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            answerFiles(listOfNotNull(uri))
        }
    private val openDocuments =
        activity.registerForActivityResult(
            ActivityResultContracts.OpenMultipleDocuments(),
        ) { uris ->
            answerFiles(uris)
        }
    private val createDocument =
        activity.registerForActivityResult(
            ActivityResultContracts.CreateDocument("application/octet-stream"),
        ) { uri -> write(uri) }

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
        val sameOrigin = isSameOrigin(parsed)
        save(fileName(contentDisposition, url)) { output ->
            val connection = URL(url).openConnection(Proxy.NO_PROXY) as? HttpURLConnection
                ?: throw IOException("Unsupported download URL: $url")
            connection.connectTimeout = DOWNLOAD_TIMEOUT_MS
            connection.readTimeout = DOWNLOAD_TIMEOUT_MS
            if (userAgent.isNotEmpty()) connection.setRequestProperty("User-Agent", userAgent)
            if (sameOrigin) {
                CookieManager.getInstance().getCookie(url)
                    ?.let { connection.setRequestProperty("Cookie", it) }
            }
            try {
                val status = connection.responseCode
                if (status !in 200..299) throw IOException("GET $url returned HTTP $status")
                connection.inputStream.use { FileUtils.copy(it, output) }
            } finally {
                connection.disconnect()
            }
        }
    }

    /** Saves a download whose bytes the page already holds, such as an exported report. */
    fun save(name: String, data: ByteArray) = save(name) { it.write(data) }

    /** Cancels any open file chooser callback when the activity detaches from the WebView. */
    fun cancelPending() {
        answerFiles(emptyList())
    }

    private fun save(name: String, write: (OutputStream) -> Unit) {
        download = Download(name, write)
        try {
            createDocument.launch(name)
        } catch (error: ActivityNotFoundException) {
            download = null
            Log.e(TAG, "No activity can save $name", error)
            Toast.makeText(
                activity,
                activity.getString(R.string.download_failed, name),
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
        activity.lifecycleScope.launch(Dispatchers.IO) {
            try {
                val output = activity.contentResolver.openOutputStream(target)
                    ?: throw IOException("No output stream for $target")
                output.use(pending.write)
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                Log.e(TAG, "Saving ${pending.name} to $target failed", error)
                withContext(Dispatchers.Main) {
                    Toast.makeText(
                        activity,
                        activity.getString(R.string.download_failed, pending.name),
                        Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }
    }

    private fun isSameOrigin(uri: Uri): Boolean = uri.scheme == arcaneOrigin.scheme &&
        uri.host == arcaneOrigin.host &&
        uri.port == arcaneOrigin.port

    private fun fileName(disposition: String, url: String): String =
        FILE_NAME.find(disposition)?.groupValues?.get(1)?.let(Uri::decode)
            ?: url.toUri().lastPathSegment
            ?: "download"

    private companion object {
        const val TAG = "DashboardPrompts"
        const val DOWNLOAD_TIMEOUT_MS = 30_000
        val FILE_NAME = Regex("""filename\*?=(?:UTF-8'')?"?([^";]+)""", RegexOption.IGNORE_CASE)
    }
}
