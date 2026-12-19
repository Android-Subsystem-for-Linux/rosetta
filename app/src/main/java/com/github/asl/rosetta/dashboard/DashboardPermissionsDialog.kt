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
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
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
    )

    private data class DialogEntry(
        val request: RuntimePermissionRequest,
        val presentation: Presentation,
    )

    private val ShieldIcon: ImageVector by lazy {
        ImageVector.Builder(
            name = "PermissionsShield",
            defaultWidth = 24.dp,
            defaultHeight = 24.dp,
            viewportWidth = 24f,
            viewportHeight = 24f,
        ).apply {
            path(
                fill = null,
                stroke = SolidColor(Color.Black),
                strokeLineWidth = 1.9f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            ) {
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
        }.build()
    }

    private val BellIcon: ImageVector by lazy {
        ImageVector.Builder(
            name = "NotificationBell",
            defaultWidth = 24.dp,
            defaultHeight = 24.dp,
            viewportWidth = 24f,
            viewportHeight = 24f,
        ).apply {
            path(
                fill = null,
                stroke = SolidColor(Color.Black),
                strokeLineWidth = 1.9f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            ) {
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
        }.build()
    }

    private val BluetoothIcon: ImageVector by lazy {
        ImageVector.Builder(
            name = "BluetoothSymbol",
            defaultWidth = 24.dp,
            defaultHeight = 24.dp,
            viewportWidth = 24f,
            viewportHeight = 24f,
        ).apply {
            path(
                fill = null,
                stroke = SolidColor(Color.Black),
                strokeLineWidth = 1.9f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            ) {
                moveTo(6.5f, 6.5f)
                lineTo(17.5f, 17.5f)
                lineTo(12f, 22f)
                verticalLineTo(2f)
                lineTo(17.5f, 6.5f)
                lineTo(6.5f, 17.5f)
            }
        }.build()
    }

    private val CheckIcon: ImageVector by lazy {
        ImageVector.Builder(
            name = "PermissionCheck",
            defaultWidth = 14.dp,
            defaultHeight = 14.dp,
            viewportWidth = 24f,
            viewportHeight = 24f,
        ).apply {
            path(
                fill = null,
                stroke = SolidColor(Color.Black),
                strokeLineWidth = 2.6f,
                strokeLineCap = StrokeCap.Round,
                strokeLineJoin = StrokeJoin.Round,
            ) {
                moveTo(5f, 12.5f)
                lineTo(9.8f, 17.2f)
                lineTo(19f, 7.2f)
            }
        }.build()
    }

    // Keyed by contributor ID strings so optional runtime modules remain decoupled from app code.
    private val Presentations: Map<String, Presentation> by lazy {
        mapOf(
            "notifications" to Presentation(
                icon = BellIcon,
                titleRes = R.string.permission_notifications_title,
                descriptionRes = R.string.permission_notifications_message,
            ),
            "bluetooth" to Presentation(
                icon = BluetoothIcon,
                titleRes = R.string.permission_bluetooth_title,
                descriptionRes = R.string.permission_bluetooth_message,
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
                activity.lifecycle.withResumed {
                    for (request in requests) {
                        val owned = request.requiredPermissions(activity).toSet()
                        request.onResult(activity, results.filterKeys { it in owned })
                    }
                }
            }
        }

        LaunchedEffect(model) {
            activity.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                if (visibleIds.isNotEmpty() || dispatchedIds.isNotEmpty()) return@repeatOnLifecycle
                val initial = resolveEntries(model.pendingPermissions(activity))
                if (initial.isEmpty()) return@repeatOnLifecycle
                delay(3.seconds)
                val ready = resolveEntries(model.pendingPermissions(activity))
                if (ready.isNotEmpty()) {
                    val ids = ready.map { it.request.id }
                    visibleIds = ids
                    selectedIds = ids
                }
            }
        }

        val entries = resolveEntries(model.permissionRequests(visibleIds))
        if (entries.isEmpty()) return

        Content(
            entries = entries,
            selectedIds = selectedIds.toSet(),
            dark = dark,
            oled = oled,
            onToggle = { id ->
                selectedIds = if (id in selectedIds) {
                    selectedIds.filterNot { it == id }
                } else {
                    selectedIds + id
                }
            },
            onAllow = {
                val allIds = entries.map { it.request.id }
                val chosen = entries
                    .filter { it.request.id in selectedIds }
                    .map { it.request }
                visibleIds = emptyList()
                selectedIds = emptyList()
                model.markPermissionsPrompted(allIds)
                if (chosen.isNotEmpty()) {
                    val permissions = chosen
                        .flatMap { it.requiredPermissions(activity) }
                        .distinct()
                        .toTypedArray()
                    if (permissions.isNotEmpty()) {
                        dispatchedIds = chosen.map { it.id }
                        launcher.launch(permissions)
                    }
                }
            },
            onSkip = {
                val allIds = entries.map { it.request.id }
                visibleIds = emptyList()
                selectedIds = emptyList()
                model.markPermissionsPrompted(allIds)
            },
        )
    }

    private fun resolveEntries(requests: List<RuntimePermissionRequest>): List<DialogEntry> =
        requests.mapNotNull { request ->
            val presentation = Presentations[request.id]
            if (presentation == null) {
                Log.w(TAG, "No App presentation registered for permission request '${request.id}'")
                null
            } else {
                DialogEntry(request, presentation)
            }
        }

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
            val single = entries.singleOrNull()
            Dialog(onDismissRequest = onSkip) {
                Column(
                    modifier = Modifier
                        .widthIn(max = 368.dp)
                        .elevatedSurface(
                            shape = RosettaTheme.Shapes.xxl,
                            backgroundColor = tokens.card,
                            borderColor = tokens.borderStrong,
                            topHighlightColor = tokens.topHighlight,
                            elevation = 16.dp,
                        )
                        .verticalScroll(rememberScrollState())
                        .padding(24.dp),
                ) {
                    if (single != null) {
                        SingleHeader(single.presentation, tokens)
                    } else {
                        MultiHeader(entries, selectedIds, tokens, onToggle)
                    }
                    Spacer(Modifier.height(22.dp))
                    ActionRow(
                        allowCount = selectedIds.size,
                        isMulti = single == null,
                        tokens = tokens,
                        onAllow = onAllow,
                        onSkip = onSkip,
                    )
                }
            }
        }
    }

    @Composable
    private fun SingleHeader(presentation: Presentation, tokens: RosettaTheme.Tokens) {
        IconBadge(icon = presentation.icon, tokens = tokens)
        Spacer(Modifier.height(16.dp))
        Text(
            text = stringResource(presentation.titleRes),
            color = tokens.ink,
            fontSize = 19.sp,
            lineHeight = 25.sp,
            letterSpacing = (-0.015).em,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.widthIn(max = 320.dp),
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = stringResource(presentation.descriptionRes),
            color = tokens.inkMuted,
            fontSize = 14.sp,
            lineHeight = 21.sp,
            modifier = Modifier.widthIn(max = 320.dp),
        )
    }

    @Composable
    private fun MultiHeader(
        entries: List<DialogEntry>,
        selectedIds: Set<String>,
        tokens: RosettaTheme.Tokens,
        onToggle: (String) -> Unit,
    ) {
        IconBadge(icon = ShieldIcon, tokens = tokens)
        Spacer(Modifier.height(16.dp))
        Text(
            text = stringResource(R.string.permissions_dialog_title),
            color = tokens.ink,
            fontSize = 19.sp,
            lineHeight = 25.sp,
            letterSpacing = (-0.015).em,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.widthIn(max = 320.dp),
        )
        Spacer(Modifier.height(8.dp))
        Text(
            text = stringResource(R.string.permissions_dialog_message),
            color = tokens.inkMuted,
            fontSize = 14.sp,
            lineHeight = 21.sp,
            modifier = Modifier.widthIn(max = 320.dp),
        )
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

    @Composable
    private fun PermissionRow(
        entry: DialogEntry,
        selected: Boolean,
        tokens: RosettaTheme.Tokens,
        onClick: () -> Unit,
    ) {
        val bg = if (selected) tokens.primarySoft else tokens.surfaceSubtle
        val border = if (selected) tokens.primary.copy(alpha = 0.28f) else tokens.border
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
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .background(
                        if (selected) tokens.primary.copy(alpha = 0.14f) else tokens.card,
                        RosettaTheme.Shapes.md,
                    )
                    .border(1.dp, border, RosettaTheme.Shapes.md),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = entry.presentation.icon,
                    contentDescription = null,
                    tint = if (selected) tokens.primary else tokens.inkMuted,
                    modifier = Modifier.size(18.dp),
                )
            }
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = stringResource(entry.presentation.titleRes),
                    color = tokens.ink,
                    fontSize = 14.sp,
                    lineHeight = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Spacer(Modifier.height(2.dp))
                Text(
                    text = stringResource(entry.presentation.descriptionRes),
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
                    .background(
                        if (selected) tokens.primary else Color.Transparent,
                        RosettaTheme.Shapes.pill,
                    )
                    .border(
                        1.5.dp,
                        if (selected) tokens.primary else tokens.borderStrong,
                        RosettaTheme.Shapes.pill,
                    ),
                contentAlignment = Alignment.Center,
            ) {
                if (selected) {
                    Icon(
                        imageVector = CheckIcon,
                        contentDescription = null,
                        tint = tokens.onPrimary,
                        modifier = Modifier.size(12.dp),
                    )
                }
            }
        }
    }

    @Composable
    private fun IconBadge(icon: ImageVector, tokens: RosettaTheme.Tokens) {
        Box(
            modifier = Modifier
                .size(42.dp)
                .background(tokens.primarySoft, RosettaTheme.Shapes.lg)
                .border(1.dp, tokens.primary.copy(alpha = 0.24f), RosettaTheme.Shapes.lg),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = tokens.primary,
                modifier = Modifier.size(20.dp),
            )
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
        val buttonShape = RosettaTheme.Shapes.lg
        val canAllow = allowCount > 0
        val allowLabel = if (isMulti && canAllow) {
            stringResource(R.string.permissions_dialog_allow_count, allowCount)
        } else {
            stringResource(R.string.permissions_dialog_allow)
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = buttonShape,
                    backgroundColor = tokens.surfaceSubtle,
                    modifier = Modifier
                        .weight(1f)
                        .defaultMinSize(minHeight = 44.dp),
                    borderColor = tokens.border,
                    onClick = onSkip,
                ).padding(horizontal = 12.dp, vertical = 10.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = stringResource(R.string.permissions_dialog_skip),
                    color = tokens.ink,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.Medium,
                    textAlign = TextAlign.Center,
                )
            }
            Spacer(Modifier.width(10.dp))
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = buttonShape,
                    backgroundColor = if (canAllow) {
                        tokens.primary
                    } else {
                        tokens.primary.copy(alpha = 0.35f)
                    },
                    modifier = Modifier
                        .weight(1.45f)
                        .defaultMinSize(minHeight = 44.dp),
                    onClick = { if (canAllow) onAllow() },
                ).padding(horizontal = 12.dp, vertical = 10.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = allowLabel,
                    color = tokens.onPrimary,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.SemiBold,
                    textAlign = TextAlign.Center,
                )
            }
        }
    }
}
