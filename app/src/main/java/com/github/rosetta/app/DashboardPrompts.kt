package com.github.rosetta.app

import android.net.Uri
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
import java.io.IOException
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.URL
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Native pickers for the page: file inputs, and save-as for downloads. */
internal class DashboardPrompts(private val activity: ComponentActivity) :
    WebChromeClient(),
    DownloadListener {
    /** A download waiting for the user to pick where it goes. */
    private class Download(val name: String, val write: (OutputStream) -> Unit)

    private var files: ValueCallback<Array<Uri>>? = null
    private var download: Download? = null

    private val openDocument =
        activity.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            answerFiles(listOfNotNull(uri))
        }
    private val openDocuments =
        activity.registerForActivityResult(
            ActivityResultContracts.OpenMultipleDocuments(),
            ::answerFiles,
        )
    private val createDocument =
        activity.registerForActivityResult(
            ActivityResultContracts.CreateDocument("application/octet-stream"),
            ::write,
        )

    override fun onShowFileChooser(
        view: WebView,
        callback: ValueCallback<Array<Uri>>,
        params: FileChooserParams,
    ): Boolean {
        answerFiles(emptyList())
        files = callback
        // WebView passes the accept attribute's raw tokens: MIME types and file extensions.
        val types = params.acceptTypes.map(String::trim).filter(String::isNotEmpty).map { token ->
            if (token.startsWith('.')) {
                MimeTypeMap.getSingleton().getMimeTypeFromExtension(token.drop(1).lowercase())
            } else {
                token
            }
        }
        val filter = types.filterNotNull().takeIf { it.isNotEmpty() && it.size == types.size }
            ?: listOf("*/*")
        if (params.mode == FileChooserParams.MODE_OPEN_MULTIPLE) {
            openDocuments.launch(filter.toTypedArray())
        } else {
            openDocument.launch(filter.toTypedArray())
        }
        return true
    }

    /** WebView takes null, not an empty array, as a cancelled chooser. */
    private fun answerFiles(uris: List<Uri>) {
        val callback = files ?: return
        files = null
        callback.onReceiveValue(uris.takeIf { it.isNotEmpty() }?.toTypedArray())
    }

    /** Downloads, such as volume backups, are fetched again with the page's cookies. */
    override fun onDownloadStart(
        url: String,
        userAgent: String?,
        contentDisposition: String?,
        mimetype: String?,
        contentLength: Long,
    ) {
        val cookie = CookieManager.getInstance().getCookie(url)
        save(fileName(contentDisposition.orEmpty(), url)) { output ->
            val connection = URL(url).openConnection() as HttpURLConnection
            cookie?.let { connection.setRequestProperty("Cookie", it) }
            try {
                val status = connection.responseCode
                if (status !in 200..299) throw IOException("GET $url returned HTTP $status")
                connection.inputStream.use { it.copyTo(output) }
            } finally {
                connection.disconnect()
            }
        }
    }

    /** Saves a download whose bytes the page already holds, such as an exported report. */
    fun save(name: String, data: ByteArray) = save(name) { it.write(data) }

    private fun save(name: String, write: (OutputStream) -> Unit) {
        download = Download(name, write)
        createDocument.launch(name)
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
            } catch (error: IOException) {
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

    private fun fileName(disposition: String, url: String): String =
        FILE_NAME.find(disposition)?.groupValues?.get(1)?.let(Uri::decode)
            ?: url.toUri().lastPathSegment
            ?: "download"

    private companion object {
        const val TAG = "DashboardPrompts"
        val FILE_NAME = Regex("""filename\*?=(?:UTF-8'')?"?([^";]+)""", RegexOption.IGNORE_CASE)
    }
}
