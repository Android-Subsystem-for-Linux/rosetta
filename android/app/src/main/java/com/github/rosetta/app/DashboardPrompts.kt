package com.github.rosetta.app

import android.net.Uri
import android.util.Log
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DatePicker
import androidx.compose.material3.DatePickerDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SelectableDates
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDatePickerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.core.net.toUri
import androidx.lifecycle.lifecycleScope
import java.io.IOException
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneOffset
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

/** Native pickers for the page: file inputs, Compose selects & date pickers, and save-as downloads. */
internal class DashboardPrompts(private val activity: ComponentActivity) :
    GeckoSession.PromptDelegate {
    private sealed interface ActivePrompt {
        val prompt: BasePrompt
        val result: GeckoResult<PromptResponse>

        class Choice(
            override val prompt: ChoicePrompt,
            val choices: List<ChoicePrompt.Choice>,
            val multiple: Boolean,
            override val result: GeckoResult<PromptResponse>,
        ) : ActivePrompt

        class Date(
            override val prompt: DateTimePrompt,
            val initialMillisUtc: Long,
            val minMillisUtc: Long?,
            val maxMillisUtc: Long?,
            override val result: GeckoResult<PromptResponse>,
        ) : ActivePrompt
    }

    private var files: Pair<FilePrompt, GeckoResult<PromptResponse>>? = null
    private var download: WebResponse? = null
    private var activePrompt by mutableStateOf<ActivePrompt?>(null)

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

    override fun onChoicePrompt(
        session: GeckoSession,
        prompt: ChoicePrompt,
    ): GeckoResult<PromptResponse> {
        val choices = prompt.choices.flatMap { it.items?.toList() ?: listOf(it) }
            .filter { !it.separator && !it.disabled }
        val result = GeckoResult<PromptResponse>()
        showPrompt(
            ActivePrompt.Choice(
                prompt = prompt,
                choices = choices,
                multiple = prompt.type == ChoicePrompt.Type.MULTIPLE,
                result = result,
            ),
        )
        return result
    }

    override fun onDateTimePrompt(
        session: GeckoSession,
        prompt: DateTimePrompt,
    ): GeckoResult<PromptResponse> {
        if (prompt.type != DateTimePrompt.Type.DATE) {
            Log.w(TAG, "No picker for date/time input type ${prompt.type}")
            return GeckoResult.fromValue(prompt.dismiss())
        }
        val result = GeckoResult<PromptResponse>()
        val initial =
            prompt.defaultValue?.ifEmpty { null }?.let(LocalDate::parse) ?: LocalDate.now()
        showPrompt(
            ActivePrompt.Date(
                prompt = prompt,
                initialMillisUtc = utcMillis(initial),
                minMillisUtc = prompt.minValue?.ifEmpty {
                    null
                }?.let { utcMillis(LocalDate.parse(it)) },
                maxMillisUtc = prompt.maxValue?.ifEmpty {
                    null
                }?.let { utcMillis(LocalDate.parse(it)) },
                result = result,
            ),
        )
        return result
    }

    /** Downloads, such as volume backups and exported reports, are saved where the user picks. */
    fun save(response: WebResponse) {
        download?.body?.close()
        download = response
        createDocument.launch(fileName(response))
    }

    @Composable
    fun Content(dark: Boolean) {
        val current = activePrompt ?: return
        RosettaTheme(dark = dark) {
            when (current) {
                is ActivePrompt.Choice -> ChoiceDialog(current)
                is ActivePrompt.Date -> DateDialog(current)
            }
        }
    }

    @Composable
    private fun ChoiceDialog(state: ActivePrompt.Choice) {
        val tokens = RosettaTheme.tokens
        val checked = remember(state) {
            mutableStateListOf<Boolean>().apply {
                state.choices.forEach { add(it.selected) }
            }
        }
        val shape = RoundedCornerShape(24.dp)
        val buttonShape = RoundedCornerShape(20.dp)
        Dialog(onDismissRequest = { dismissPrompt(state) }) {
            Column(
                modifier = Modifier
                    .widthIn(min = 280.dp, max = 380.dp)
                    .background(tokens.card, shape)
                    .border(1.dp, tokens.border, shape)
                    .padding(20.dp),
            ) {
                val title = state.prompt.title?.ifEmpty { null }
                if (title != null) {
                    Text(
                        text = title,
                        color = tokens.ink,
                        fontSize = 18.sp,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.padding(bottom = 12.dp),
                    )
                }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(max = 360.dp)
                        .verticalScroll(rememberScrollState()),
                ) {
                    state.choices.forEachIndexed { index, choice ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .defaultMinSize(minHeight = 48.dp)
                                .clip(RoundedCornerShape(12.dp))
                                .clickable {
                                    if (state.multiple) {
                                        checked[index] = !checked[index]
                                    } else {
                                        completePrompt(state, state.prompt.confirm(choice))
                                    }
                                }
                                .padding(horizontal = 4.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            if (state.multiple) {
                                Checkbox(
                                    checked = checked[index],
                                    onCheckedChange = { checked[index] = it },
                                )
                            } else {
                                RadioButton(
                                    selected = choice.selected,
                                    onClick = {
                                        completePrompt(state, state.prompt.confirm(choice))
                                    },
                                )
                            }
                            Spacer(Modifier.width(8.dp))
                            Text(
                                text = choice.label,
                                color = tokens.ink,
                                fontSize = 15.sp,
                            )
                        }
                    }
                }
                if (state.multiple) {
                    Spacer(Modifier.height(16.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.End,
                    ) {
                        Box(
                            modifier = Modifier
                                .defaultMinSize(minHeight = 40.dp)
                                .clip(buttonShape)
                                .clickable { dismissPrompt(state) }
                                .padding(horizontal = 16.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(android.R.string.cancel),
                                color = tokens.primary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        Box(
                            modifier = Modifier
                                .defaultMinSize(minHeight = 40.dp)
                                .clip(buttonShape)
                                .background(tokens.primary)
                                .clickable {
                                    val selected = state.choices
                                        .filterIndexed { i, _ -> checked[i] }
                                        .toTypedArray()
                                    completePrompt(state, state.prompt.confirm(selected))
                                }
                                .padding(horizontal = 18.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(android.R.string.ok),
                                color = tokens.onPrimary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                    }
                }
            }
        }
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun DateDialog(state: ActivePrompt.Date) {
        val selectable = remember(state.minMillisUtc, state.maxMillisUtc) {
            object : SelectableDates {
                override fun isSelectableDate(utcTimeMillis: Long): Boolean {
                    val min = state.minMillisUtc
                    val max = state.maxMillisUtc
                    return (min == null || utcTimeMillis >= min) &&
                        (max == null || utcTimeMillis <= max)
                }
            }
        }
        val pickerState = rememberDatePickerState(
            initialSelectedDateMillis = state.initialMillisUtc,
            selectableDates = selectable,
        )
        DatePickerDialog(
            onDismissRequest = { dismissPrompt(state) },
            confirmButton = {
                TextButton(
                    onClick = {
                        val selected = pickerState.selectedDateMillis
                        if (selected != null) {
                            val date = Instant.ofEpochMilli(selected)
                                .atZone(ZoneOffset.UTC)
                                .toLocalDate()
                                .toString()
                            completePrompt(state, state.prompt.confirm(date))
                        } else {
                            dismissPrompt(state)
                        }
                    },
                ) {
                    Text(stringResource(android.R.string.ok))
                }
            },
            dismissButton = {
                TextButton(onClick = { dismissPrompt(state) }) {
                    Text(stringResource(android.R.string.cancel))
                }
            },
        ) {
            DatePicker(state = pickerState)
        }
    }

    private fun showPrompt(next: ActivePrompt) {
        activePrompt?.let(::dismissPrompt)
        next.prompt.delegate = object : GeckoSession.PromptDelegate.PromptInstanceDelegate {
            override fun onPromptDismiss(prompt: BasePrompt) {
                if (activePrompt?.prompt === prompt) activePrompt = null
            }
        }
        activePrompt = next
    }

    private fun completePrompt(current: ActivePrompt, response: PromptResponse) {
        if (activePrompt === current) activePrompt = null
        if (!current.prompt.isComplete) current.result.complete(response)
    }

    private fun dismissPrompt(current: ActivePrompt) {
        if (activePrompt === current) activePrompt = null
        if (!current.prompt.isComplete) current.result.complete(current.prompt.dismiss())
    }

    private fun answerFiles(response: (FilePrompt) -> PromptResponse?) {
        val (prompt, result) = files ?: return
        files = null
        result.complete(response(prompt) ?: prompt.dismiss())
    }

    private fun utcMillis(date: LocalDate): Long =
        date.atStartOfDay(ZoneOffset.UTC).toInstant().toEpochMilli()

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
