package com.github.asl.rosetta.dashboard

import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathBuilder
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.withResumed
import com.github.asl.foundation.RuntimePermissionRequest
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Unified runtime-permission onboarding dialog driven by framework [RuntimePermissionRequest] SPI
 * contributors. Presents a single compact explainer when one capability is pending, or a
 * selectable checklist card when multiple subsystems request permissions together.
 */
internal object DashboardPermissionsDialog {
    private const val TAG = "DashboardPermissions"

    private data class Presentation(
        val icon: ImageVector,
        @param:StringRes val titleRes: Int,
        @param:StringRes val descriptionRes: Int,
        val defaultSelected: Boolean = true,
    )

    private data class DialogEntry(val request: RuntimePermissionRequest, val ui: Presentation)

    private val ShieldIcon by lazy {
        strokeIcon("PermissionsShield") {
            moveTo(12f, 3f)
            lineTo(19f, 6f)
            verticalLineTo(11.5f)
            curveTo(19f, 16.2f, 15.9f, 19.8f, 12f, 21f)
            curveTo(8.1f, 19.8f, 5f, 16.2f, 5f, 11.5f)
            verticalLineTo(6f)
            close()
            moveTo(9.2f, 12.1f)
            lineTo(11.1f, 14f)
            lineTo(15f, 9.8f)
        }
    }

    private val CheckIcon by lazy {
        strokeIcon("PermissionCheck", size = 14.dp, strokeWidth = 2.6f) {
            moveTo(5f, 12.5f)
            lineTo(9.8f, 17.2f)
            lineTo(19f, 7.2f)
        }
    }

    // Keyed by contributor ID strings so optional runtime modules remain decoupled from app code.
    private val Presentations by lazy {
        val bell = strokeIcon("NotificationBell") {
            moveTo(6f, 10f)
            curveTo(6f, 6.7f, 8.7f, 4f, 12f, 4f)
            curveTo(15.3f, 4f, 18f, 6.7f, 18f, 10f)
            verticalLineTo(14.5f)
            lineTo(19.8f, 17.2f)
            curveTo(20.1f, 17.7f, 19.7f, 18.3f, 19.1f, 18.3f)
            horizontalLineTo(4.9f)
            curveTo(4.3f, 18.3f, 3.9f, 17.7f, 4.2f, 17.2f)
            lineTo(6f, 14.5f)
            close()
            moveTo(9.8f, 18.5f)
            curveTo(10.2f, 19.8f, 11.1f, 20.5f, 12f, 20.5f)
            curveTo(12.9f, 20.5f, 13.8f, 19.8f, 14.2f, 18.5f)
        }
        val bluetooth = strokeIcon("BluetoothSymbol") {
            moveTo(6.5f, 6.5f)
            lineTo(17.5f, 17.5f)
            lineTo(12f, 22f)
            verticalLineTo(2f)
            lineTo(17.5f, 6.5f)
            lineTo(6.5f, 17.5f)
        }
        val microphone = strokeIcon("MicrophoneSymbol") {
            moveTo(12f, 3f)
            curveTo(10.3f, 3f, 9f, 4.3f, 9f, 6f)
            verticalLineTo(11f)
            curveTo(9f, 12.7f, 10.3f, 14f, 12f, 14f)
            curveTo(13.7f, 14f, 15f, 12.7f, 15f, 11f)
            verticalLineTo(6f)
            curveTo(15f, 4.3f, 13.7f, 3f, 12f, 3f)
            close()
            moveTo(6f, 11f)
            curveTo(6f, 14.3f, 8.7f, 17f, 12f, 17f)
            curveTo(15.3f, 17f, 18f, 14.3f, 18f, 11f)
            moveTo(12f, 17f)
            verticalLineTo(21f)
            moveTo(8.5f, 21f)
            horizontalLineTo(15.5f)
        }
        val camera = strokeIcon("CameraSymbol") {
            moveTo(4f, 7.5f)
            horizontalLineTo(7.2f)
            lineTo(8.8f, 5f)
            horizontalLineTo(15.2f)
            lineTo(16.8f, 7.5f)
            horizontalLineTo(20f)
            curveTo(20.6f, 7.5f, 21f, 7.9f, 21f, 8.5f)
            verticalLineTo(18f)
            curveTo(21f, 18.6f, 20.6f, 19f, 20f, 19f)
            horizontalLineTo(4f)
            curveTo(3.4f, 19f, 3f, 18.6f, 3f, 18f)
            verticalLineTo(8.5f)
            curveTo(3f, 7.9f, 3.4f, 7.5f, 4f, 7.5f)
            close()
            moveTo(12f, 9.8f)
            curveTo(10.1f, 9.8f, 8.5f, 11.4f, 8.5f, 13.3f)
            curveTo(8.5f, 15.2f, 10.1f, 16.8f, 12f, 16.8f)
            curveTo(13.9f, 16.8f, 15.5f, 15.2f, 15.5f, 13.3f)
            curveTo(15.5f, 11.4f, 13.9f, 9.8f, 12f, 9.8f)
            close()
        }
        mapOf(
            "notifications" to Presentation(
                bell,
                R.string.permission_notifications_title,
                R.string.permission_notifications_message,
            ),
            "bluetooth" to Presentation(
                bluetooth,
                R.string.permission_bluetooth_title,
                R.string.permission_bluetooth_message,
            ),
            "microphone" to Presentation(
                microphone,
                R.string.permission_microphone_title,
                R.string.permission_microphone_message,
                defaultSelected = false,
            ),
            "camera" to Presentation(
                camera,
                R.string.permission_camera_title,
                R.string.permission_camera_message,
                defaultSelected = false,
            ),
        )
    }

    @Composable
    fun Offer(activity: ComponentActivity, model: MainViewModel, dark: Boolean, oled: Boolean) {
        var visibleIds by rememberSaveable { mutableStateOf(emptyList<String>()) }
        var selectedIds by rememberSaveable { mutableStateOf(emptyList<String>()) }
        var dispatchedIds by rememberSaveable { mutableStateOf(emptyList<String>()) }

        val launcher = rememberLauncherForActivityResult(
            ActivityResultContracts.RequestMultiplePermissions(),
        ) { results ->
            val targetIds = dispatchedIds
            dispatchedIds = emptyList()
            if (targetIds.isEmpty()) return@rememberLauncherForActivityResult
            val requests = model.permissionRequests(targetIds)
            activity.lifecycleScope.launch {
                for (request in requests) {
                    activity.lifecycle.withResumed {}
                    val owned = request.requiredPermissions(activity).toSet()
                    request.onResult(activity, results.filterKeys { it in owned })
                }
            }
        }

        LaunchedEffect(model) {
            activity.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                if (visibleIds.isNotEmpty() || dispatchedIds.isNotEmpty()) return@repeatOnLifecycle
                if (resolveEntries(model.pendingPermissions(activity)).isEmpty()) {
                    return@repeatOnLifecycle
                }
                delay(3.seconds)
                val ready = resolveEntries(model.pendingPermissions(activity))
                if (ready.isNotEmpty()) {
                    val ids = ready.map { it.request.id }
                    visibleIds = ids
                    selectedIds = if (ready.size == 1) {
                        ids
                    } else {
                        ready.filter { it.ui.defaultSelected }.map { it.request.id }
                    }
                }
            }
        }

        val entries = resolveEntries(model.permissionRequests(visibleIds))
        if (entries.isEmpty()) return
        val dismiss = {
            visibleIds = emptyList()
            selectedIds = emptyList()
            model.markPermissionsPrompted(entries.map { it.request.id })
        }

        Content(
            entries = entries,
            selectedIds = selectedIds.toSet(),
            dark = dark,
            oled = oled,
            onToggle = { id ->
                selectedIds = if (id in selectedIds) selectedIds - id else selectedIds + id
            },
            onAllow = {
                val chosen = entries.filter { it.request.id in selectedIds }.map { it.request }
                dismiss()
                val perms = chosen.flatMap { it.requiredPermissions(activity) }
                    .distinct()
                    .toTypedArray()
                if (perms.isNotEmpty()) {
                    dispatchedIds = chosen.map { it.id }
                    launcher.launch(perms)
                }
            },
            onSkip = dismiss,
        )
    }

    private fun resolveEntries(requests: List<RuntimePermissionRequest>): List<DialogEntry> =
        requests.mapNotNull { request ->
            val ui = Presentations[request.id]
            if (ui == null) {
                Log.w(TAG, "No App presentation registered for permission request '${request.id}'")
                null
            } else {
                DialogEntry(request, ui)
            }
        }

    private fun strokeIcon(
        name: String,
        size: Dp = 24.dp,
        strokeWidth: Float = 1.9f,
        block: PathBuilder.() -> Unit,
    ): ImageVector = ImageVector.Builder(name, size, size, 24f, 24f).apply {
        path(
            fill = null,
            stroke = SolidColor(Color.Black),
            strokeLineWidth = strokeWidth,
            strokeLineCap = StrokeCap.Round,
            strokeLineJoin = StrokeJoin.Round,
            pathBuilder = block,
        )
    }.build()

    @Composable
    private fun Content(
        entries: List<DialogEntry>,
        selectedIds: Set<String>,
        dark: Boolean,
        oled: Boolean,
        onToggle: (String) -> Unit,
        onAllow: () -> Unit,
        onSkip: () -> Unit,
    ) {
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            val single = entries.singleOrNull()?.ui
            Dialog(onDismissRequest = onSkip) {
                Column(
                    modifier = Modifier
                        .widthIn(max = 368.dp)
                        .elevatedSurface(
                            RosettaTheme.Shapes.xxl,
                            tokens.card,
                            tokens.borderStrong,
                            tokens.topHighlight,
                            16.dp,
                        )
                        .verticalScroll(rememberScrollState())
                        .padding(24.dp),
                ) {
                    DialogHeader(
                        icon = single?.icon ?: ShieldIcon,
                        titleRes = single?.titleRes ?: R.string.permissions_dialog_title,
                        descriptionRes = single?.descriptionRes
                            ?: R.string.permissions_dialog_message,
                        tokens = tokens,
                    )
                    if (single == null) {
                        Spacer(Modifier.height(16.dp))
                        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                            for (entry in entries) {
                                PermissionRow(
                                    entry = entry,
                                    selected = entry.request.id in selectedIds,
                                    tokens = tokens,
                                    onClick = { onToggle(entry.request.id) },
                                )
                            }
                        }
                    }
                    Spacer(Modifier.height(22.dp))
                    ActionRow(selectedIds.size, single == null, tokens, onAllow, onSkip)
                }
            }
        }
    }

    @Composable
    private fun DialogHeader(
        icon: ImageVector,
        @StringRes titleRes: Int,
        @StringRes descriptionRes: Int,
        tokens: RosettaTheme.Tokens,
    ) {
        IconTile(
            icon = icon,
            tileSize = 42.dp,
            iconSize = 20.dp,
            shape = RosettaTheme.Shapes.lg,
            background = tokens.primarySoft,
            borderColor = tokens.primary.copy(alpha = 0.24f),
            tint = tokens.primary,
        )
        Spacer(Modifier.height(16.dp))
        Text(
            text = stringResource(titleRes),
            color = tokens.ink,
            style = MaterialTheme.typography.titleLarge,
            modifier = Modifier.widthIn(max = 320.dp),
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = stringResource(descriptionRes),
            color = tokens.inkMuted,
            fontSize = 14.sp,
            lineHeight = 21.sp,
            modifier = Modifier.widthIn(max = 320.dp),
        )
    }

    @Composable
    private fun PermissionRow(
        entry: DialogEntry,
        selected: Boolean,
        tokens: RosettaTheme.Tokens,
        onClick: () -> Unit,
    ) {
        val bg = if (selected) tokens.primarySoft else tokens.surfaceSubtle
        val border = if (selected) tokens.primary.copy(alpha = 0.28f) else tokens.border
        val tileBg = if (selected) tokens.primary.copy(alpha = 0.14f) else tokens.card
        val checkBg = if (selected) tokens.primary else Color.Transparent
        val checkBorder = if (selected) tokens.primary else tokens.borderStrong
        Row(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.xl,
                backgroundColor = bg,
                modifier = Modifier.fillMaxWidth(),
                borderColor = border,
                key = entry.request.id,
                role = Role.Checkbox,
                selected = selected,
                onClick = onClick,
            ).padding(12.dp),
            verticalAlignment = Alignment.Top,
        ) {
            IconTile(
                icon = entry.ui.icon,
                tileSize = 34.dp,
                iconSize = 18.dp,
                shape = RosettaTheme.Shapes.md,
                background = tileBg,
                borderColor = border,
                tint = if (selected) tokens.primary else tokens.inkMuted,
            )
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    stringResource(entry.ui.titleRes),
                    color = tokens.ink,
                    style = MaterialTheme.typography.titleSmall,
                )
                Spacer(Modifier.height(2.dp))
                Text(
                    stringResource(entry.ui.descriptionRes),
                    color = tokens.inkMuted,
                    fontSize = 12.5.sp,
                    lineHeight = 18.sp,
                )
            }
            Spacer(Modifier.width(10.dp))
            Box(
                modifier = Modifier
                    .padding(top = 2.dp)
                    .size(20.dp)
                    .background(checkBg, RosettaTheme.Shapes.pill)
                    .border(1.5.dp, checkBorder, RosettaTheme.Shapes.pill),
                contentAlignment = Alignment.Center,
            ) {
                if (selected) Icon(CheckIcon, null, Modifier.size(12.dp), tint = tokens.onPrimary)
            }
        }
    }

    @Composable
    private fun IconTile(
        icon: ImageVector,
        tileSize: Dp,
        iconSize: Dp,
        shape: Shape,
        background: Color,
        borderColor: Color,
        tint: Color,
    ) {
        Box(
            modifier = Modifier
                .size(tileSize)
                .background(background, shape)
                .border(1.dp, borderColor, shape),
            contentAlignment = Alignment.Center,
        ) {
            Icon(icon, null, Modifier.size(iconSize), tint = tint)
        }
    }

    @Composable
    private fun ActionRow(
        allowCount: Int,
        isMulti: Boolean,
        tokens: RosettaTheme.Tokens,
        onAllow: () -> Unit,
        onSkip: () -> Unit,
    ) {
        val canAllow = allowCount > 0
        val allowLabel = if (isMulti && canAllow) {
            stringResource(R.string.permissions_dialog_allow_count, allowCount)
        } else {
            stringResource(R.string.permissions_dialog_allow)
        }
        Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            DialogButton(
                label = stringResource(R.string.permissions_dialog_skip),
                primary = false,
                enabled = true,
                tokens = tokens,
                modifier = Modifier.weight(1f),
                onClick = onSkip,
            )
            Spacer(Modifier.width(10.dp))
            DialogButton(
                label = allowLabel,
                primary = true,
                enabled = canAllow,
                tokens = tokens,
                modifier = Modifier.weight(1.45f),
                onClick = onAllow,
            )
        }
    }

    @Composable
    private fun DialogButton(
        label: String,
        primary: Boolean,
        enabled: Boolean,
        tokens: RosettaTheme.Tokens,
        modifier: Modifier,
        onClick: () -> Unit,
    ) {
        val bg = when {
            !primary -> tokens.surfaceSubtle
            enabled -> tokens.primary
            else -> tokens.primary.copy(alpha = 0.35f)
        }
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.lg,
                backgroundColor = bg,
                modifier = modifier.defaultMinSize(minHeight = 44.dp),
                borderColor = if (primary) null else tokens.border,
                onClick = { if (enabled) onClick() },
            ).padding(horizontal = 12.dp, vertical = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                label,
                color = if (primary) tokens.onPrimary else tokens.ink,
                fontSize = 14.sp,
                fontWeight = if (primary) FontWeight.SemiBold else FontWeight.Medium,
                textAlign = TextAlign.Center,
            )
        }
    }
}
