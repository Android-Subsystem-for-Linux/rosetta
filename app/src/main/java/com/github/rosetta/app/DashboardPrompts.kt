package com.github.rosetta.app

import android.app.AlertDialog
import android.app.DatePickerDialog
import android.net.Uri
import android.util.Log
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.net.toUri
import androidx.lifecycle.lifecycleScope
import java.io.IOException
import java.time.LocalDate
import java.time.ZoneId
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoSession.PromptDelegate.BasePrompt
import org.mozilla.geckoview.GeckoSession.PromptDelegate.ChoicePrompt
import org.mozilla.geckoview.GeckoSession.PromptDelegate.DateTimePrompt
import org.mozilla.geckoview.GeckoSession.PromptDelegate.FilePrompt
import org.mozilla.geckoview.GeckoSession.PromptDelegate.PromptResponse
import org.mozilla.geckoview.WebResponse

/** Native pickers for the page: file inputs, selects, date inputs and save-as for downloads. */
internal class DashboardPrompts(private val activity: ComponentActivity) :
    GeckoSession.PromptDelegate {
    private var files: Pair<FilePrompt, GeckoResult<PromptResponse>>? = null
    private var download: WebResponse? = null

    private val openDocument =
        activity.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            answerFiles { prompt -> uri?.let { prompt.confirm(activity, it) } }
        }
    private val openDocuments =
        activity.registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) {
            answerFiles { prompt ->
                it.takeIf(List<Uri>::isNotEmpty)?.let { uris ->
                    prompt.confirm(activity, uris.toTypedArray())
                }
            }
        }
    private val createDocument =
        activity.registerForActivityResult(
            ActivityResultContracts.CreateDocument("application/octet-stream"),
        ) { uri -> write(uri) }

    override fun onFilePrompt(
        session: GeckoSession,
        prompt: FilePrompt,
    ): GeckoResult<PromptResponse> {
        answerFiles { null }
        val result = GeckoResult<PromptResponse>()
        files = prompt to result
        // Gecko passes the accept attribute's raw tokens: MIME types and file extensions.
        val types = prompt.mimeTypes.orEmpty().map { token ->
            if (token.startsWith('.')) {
                MimeTypeMap.getSingleton().getMimeTypeFromExtension(token.drop(1).lowercase())
            } else {
                token
            }
        }
        val filter = types.filterNotNull().takeIf { it.isNotEmpty() && it.size == types.size }
            ?: listOf("*/*")
        if (prompt.type == FilePrompt.Type.MULTIPLE) {
            openDocuments.launch(filter.toTypedArray())
        } else {
            openDocument.launch(filter.toTypedArray())
        }
        return result
    }

    private fun answerFiles(response: (FilePrompt) -> PromptResponse?) {
        val (prompt, result) = files ?: return
        files = null
        result.complete(response(prompt) ?: prompt.dismiss())
    }

    override fun onChoicePrompt(
        session: GeckoSession,
        prompt: ChoicePrompt,
    ): GeckoResult<PromptResponse> {
        val choices = prompt.choices.flatMap { it.items?.toList() ?: listOf(it) }
            .filter { !it.separator && !it.disabled }
        val labels = choices.map { it.label }.toTypedArray()
        val result = GeckoResult<PromptResponse>()
        val builder = AlertDialog.Builder(activity).setTitle(prompt.title?.ifEmpty { null })
        if (prompt.type == ChoicePrompt.Type.MULTIPLE) {
            val checked = BooleanArray(choices.size) { choices[it].selected }
            builder.setMultiChoiceItems(labels, checked) { _, index, on -> checked[index] = on }
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(android.R.string.ok) { _, _ ->
                    result.complete(
                        prompt.confirm(choices.filterIndexed { i, _ -> checked[i] }.toTypedArray()),
                    )
                }
        } else {
            builder.setSingleChoiceItems(
                labels,
                choices.indexOfFirst {
                    it.selected
                },
            ) { dialog, i ->
                result.complete(prompt.confirm(choices[i]))
                dialog.dismiss()
            }
        }
        show(builder.create(), prompt, result)
        return result
    }

    override fun onDateTimePrompt(
        session: GeckoSession,
        prompt: DateTimePrompt,
    ): GeckoResult<PromptResponse> {
        // The web UI only declares type="date"; other kinds have no picker here.
        if (prompt.type != DateTimePrompt.Type.DATE) {
            Log.w(TAG, "No picker for date/time input type ${prompt.type}")
            return GeckoResult.fromValue(prompt.dismiss())
        }
        val result = GeckoResult<PromptResponse>()
        val initial =
            prompt.defaultValue?.ifEmpty { null }?.let(LocalDate::parse) ?: LocalDate.now()
        val dialog = DatePickerDialog(
            activity,
            { _, year, month, day ->
                result.complete(prompt.confirm(LocalDate.of(year, month + 1, day).toString()))
            },
            initial.year,
            initial.monthValue - 1,
            initial.dayOfMonth,
        )
        prompt.minValue?.ifEmpty { null }?.let { dialog.datePicker.minDate = epochMillis(it) }
        prompt.maxValue?.ifEmpty { null }?.let { dialog.datePicker.maxDate = epochMillis(it) }
        show(dialog, prompt, result)
        return result
    }

    private fun epochMillis(date: String) =
        LocalDate.parse(date).atStartOfDay(ZoneId.systemDefault()).toInstant().toEpochMilli()

    /** Every way out of the dialog answers the prompt; Gecko can also withdraw it first. */
    private fun show(
        dialog: android.app.Dialog,
        prompt: BasePrompt,
        result: GeckoResult<PromptResponse>,
    ) {
        dialog.setOnDismissListener { if (!prompt.isComplete) result.complete(prompt.dismiss()) }
        prompt.delegate = object : GeckoSession.PromptDelegate.PromptInstanceDelegate {
            override fun onPromptDismiss(prompt: BasePrompt) = dialog.dismiss()
        }
        dialog.show()
    }

    /** Downloads, such as volume backups and exported reports, are saved where the user picks. */
    fun save(response: WebResponse) {
        download?.body?.close()
        download = response
        createDocument.launch(fileName(response))
    }

    private fun write(target: Uri?) {
        val response = download ?: return
        download = null
        val body = response.body
        if (target == null || body == null) {
            body?.close()
            return
        }
        val name = fileName(response)
        activity.lifecycleScope.launch(Dispatchers.IO) {
            try {
                val output = activity.contentResolver.openOutputStream(target)
                    ?: throw IOException("No output stream for $target")
                output.use { out -> body.use { it.copyTo(out) } }
            } catch (error: IOException) {
                Log.e(TAG, "Saving ${response.uri} to $target failed", error)
                withContext(Dispatchers.Main) {
                    Toast.makeText(
                        activity,
                        activity.getString(R.string.download_failed, name),
                        Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }
    }

    private fun fileName(response: WebResponse): String {
        val disposition = response.headers["Content-Disposition"].orEmpty()
        return FILE_NAME.find(disposition)?.groupValues?.get(1)?.let(Uri::decode)
            ?: response.uri.toUri().lastPathSegment
            ?: "download"
    }

    private companion object {
        const val TAG = "DashboardPrompts"
        val FILE_NAME = Regex("""filename\*?=(?:UTF-8'')?"?([^";]+)""", RegexOption.IGNORE_CASE)
    }
}
