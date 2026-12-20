package com.github.asl.rosetta.dashboard

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.Settings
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
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Live runtime-permission overview dialog driven by framework [com.github.asl.foundation.RuntimePermission]
 * SPI contributors. Displays every applicable permission and its current Android grant state,
 * delegating all granting and revocation to Android's native permission prompts and System Settings.
 */
internal object DashboardPermissionsDialog {
    private const val TAG = "DashboardPermissions"

    private data class Presentation(
        val icon: ImageVector,
        @param:StringRes val titleRes: Int,
        @param:StringRes val descriptionRes: Int,
    )

    private data class RowEntry(val item: PermissionStateTracker.Item, val ui: Presentation)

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
        strokeIcon("PermissionCheck", size = 12.dp, strokeWidth = 2.6f) {
            moveTo(5f, 12.5f)
            lineTo(9.8f, 17.2f)
            lineTo(19f, 7.2f)
        }
    }

    private val ChevronRightIcon by lazy {
        strokeIcon("PermissionChevronRight", size = 16.dp, strokeWidth = 2.1f) {
            moveTo(9f, 6f)
            lineTo(15f, 12f)
            lineTo(9f, 18f)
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
            ),
            "camera" to Presentation(
                camera,
                R.string.permission_camera_title,
                R.string.permission_camera_message,
            ),
        )
    }

    @Composable
    fun Host(
        activity: ComponentActivity,
        model: MainViewModel,
        interactive: Boolean,
        dark: Boolean,
        oled: Boolean,
    ) {
        val items by model.permissionItems.collectAsStateWithLifecycle()
        val visible by model.permissionsDialogVisible.collectAsStateWithLifecycle()

        val launcher = rememberLauncherForActivityResult(
            ActivityResultContracts.RequestMultiplePermissions(),
        ) { results ->
            activity.lifecycleScope.launch {
                model.onPermissionRequestResult(activity, results)
            }
        }

        // Re-inspect live OS permission state whenever the activity resumes (including returns
        // from Android System Settings) so newly granted capabilities synchronize immediately.
        LaunchedEffect(activity, model) {
            activity.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                model.refreshPermissions(activity)
            }
        }

        LaunchedEffect(activity, model, visible) {
            if (visible) {
                model.refreshPermissions(activity)
            }
        }

        LaunchedEffect(activity, model, interactive) {
            if (!interactive || model.hasEvaluatedAutoOffer) return@LaunchedEffect
            activity.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                if (model.hasEvaluatedAutoOffer) return@repeatOnLifecycle
                delay(3.seconds)
                model.evaluateAutoOpenPermissions(activity)
            }
        }

        if (!visible || !interactive) return
        val entries = resolveEntries(items)
        if (entries.isEmpty()) return

        Content(
            entries = entries,
            dark = dark,
            oled = oled,
            onRequestPermission = { item ->
                when (item.state) {
                    PermissionStateTracker.GrantState.GRANTED -> Unit

                    PermissionStateTracker.GrantState.MISSING -> {
                        val perms = item.entry.missingPermissions.toTypedArray()
                        if (perms.isNotEmpty()) {
                            launcher.launch(perms)
                        }
                    }

                    PermissionStateTracker.GrantState.NEEDS_SETTINGS -> openAppSettings(activity)
                }
            },
            onOpenSettings = { openAppSettings(activity) },
            onDismiss = model::dismissPermissionsDialog,
        )
    }

    private fun resolveEntries(items: List<PermissionStateTracker.Item>): List<RowEntry> =
        items.mapNotNull { item ->
            val ui = Presentations[item.id]
            if (ui == null) {
                Log.w(TAG, "No App presentation registered for permission '${item.id}'")
                null
            } else {
                RowEntry(item, ui)
            }
        }

    private fun openAppSettings(activity: ComponentActivity) {
        val intent = Intent(
            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.fromParts("package", activity.packageName, null),
        )
        try {
            activity.startActivity(intent)
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "Unable to open Android application settings", error)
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
        entries: List<RowEntry>,
        dark: Boolean,
        oled: Boolean,
        onRequestPermission: (PermissionStateTracker.Item) -> Unit,
        onOpenSettings: () -> Unit,
        onDismiss: () -> Unit,
    ) {
        val missingCount = entries.count { !it.item.isGranted }
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            Dialog(onDismissRequest = onDismiss) {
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
                        missingCount = missingCount,
                        totalCount = entries.size,
                        tokens = tokens,
                    )
                    Spacer(Modifier.height(16.dp))
                    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        for (entry in entries) {
                            PermissionRow(
                                entry = entry,
                                tokens = tokens,
                                onClick = { onRequestPermission(entry.item) },
                            )
                        }
                    }
                    Spacer(Modifier.height(22.dp))
                    ActionRow(
                        missingCount = missingCount,
                        tokens = tokens,
                        onOpenSettings = onOpenSettings,
                        onDismiss = onDismiss,
                    )
                }
            }
        }
    }

    @Composable
    private fun DialogHeader(missingCount: Int, totalCount: Int, tokens: RosettaTheme.Tokens) {
        val allGranted = missingCount == 0
        val badgeText = if (allGranted) {
            stringResource(R.string.permissions_dialog_summary_all_granted_badge)
        } else {
            stringResource(
                R.string.permissions_dialog_summary_missing_badge,
                missingCount,
                totalCount,
            )
        }
        val badgeColor = if (allGranted) tokens.success else tokens.primary
        val summaryRes = if (allGranted) {
            R.string.permissions_dialog_message_all_granted
        } else {
            R.string.permissions_dialog_message_missing
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconTile(
                icon = ShieldIcon,
                tileSize = 42.dp,
                iconSize = 20.dp,
                shape = RosettaTheme.Shapes.lg,
                background = badgeColor.copy(alpha = 0.14f),
                borderColor = badgeColor.copy(alpha = 0.28f),
                tint = badgeColor,
            )
            Spacer(Modifier.weight(1f))
            SummaryBadge(text = badgeText, color = badgeColor)
        }
        Spacer(Modifier.height(14.dp))
        Text(
            text = stringResource(R.string.permissions_dialog_title),
            color = tokens.ink,
            style = MaterialTheme.typography.titleLarge,
            modifier = Modifier.widthIn(max = 320.dp),
        )
        Spacer(Modifier.height(6.dp))
        Text(
            text = stringResource(summaryRes),
            color = tokens.inkMuted,
            fontSize = 13.5.sp,
            lineHeight = 20.sp,
            modifier = Modifier.widthIn(max = 320.dp),
        )
    }

    @Composable
    private fun SummaryBadge(text: String, color: Color) {
        Box(
            modifier = Modifier
                .background(color.copy(alpha = 0.14f), RosettaTheme.Shapes.pill)
                .border(1.dp, color.copy(alpha = 0.28f), RosettaTheme.Shapes.pill)
                .padding(horizontal = 10.dp, vertical = 4.dp),
        ) {
            Text(
                text = text,
                color = color,
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }

    @Composable
    private fun PermissionRow(entry: RowEntry, tokens: RosettaTheme.Tokens, onClick: () -> Unit) {
        val state = entry.item.state
        val accent = when (state) {
            PermissionStateTracker.GrantState.GRANTED -> tokens.success
            PermissionStateTracker.GrantState.MISSING -> tokens.primary
            PermissionStateTracker.GrantState.NEEDS_SETTINGS -> tokens.warning
        }
        val rowModifier = when (state) {
            PermissionStateTracker.GrantState.GRANTED ->
                Modifier
                    .fillMaxWidth()
                    .background(tokens.surfaceSubtle, RosettaTheme.Shapes.xl)
                    .border(1.dp, tokens.border, RosettaTheme.Shapes.xl)
                    .padding(12.dp)

            PermissionStateTracker.GrantState.MISSING,
            PermissionStateTracker.GrantState.NEEDS_SETTINGS,
            -> RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.xl,
                backgroundColor = accent.copy(alpha = 0.10f),
                modifier = Modifier.fillMaxWidth(),
                borderColor = accent.copy(alpha = 0.28f),
                key = entry.item.id,
                role = Role.Button,
                onClick = onClick,
            ).padding(12.dp)
        }
        Row(
            modifier = rowModifier,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconTile(
                icon = entry.ui.icon,
                tileSize = 34.dp,
                iconSize = 18.dp,
                shape = RosettaTheme.Shapes.md,
                background = accent.copy(alpha = 0.14f),
                borderColor = accent.copy(alpha = 0.26f),
                tint = accent,
            )
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = stringResource(entry.ui.titleRes),
                        color = tokens.ink,
                        style = MaterialTheme.typography.titleSmall,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(Modifier.width(8.dp))
                    StatusPill(state = state, accent = accent)
                }
                Spacer(Modifier.height(3.dp))
                Text(
                    text = stringResource(entry.ui.descriptionRes),
                    color = tokens.inkMuted,
                    fontSize = 12.5.sp,
                    lineHeight = 18.sp,
                )
            }
            if (state != PermissionStateTracker.GrantState.GRANTED) {
                Spacer(Modifier.width(6.dp))
                Icon(
                    imageVector = ChevronRightIcon,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = tokens.inkMuted,
                )
            }
        }
    }

    @Composable
    private fun StatusPill(state: PermissionStateTracker.GrantState, accent: Color) {
        val labelRes = when (state) {
            PermissionStateTracker.GrantState.GRANTED -> R.string.permissions_status_granted
            PermissionStateTracker.GrantState.MISSING -> R.string.permissions_status_missing
            PermissionStateTracker.GrantState.NEEDS_SETTINGS -> R.string.permissions_status_settings
        }
        Row(
            modifier = Modifier
                .background(accent.copy(alpha = 0.14f), RosettaTheme.Shapes.pill)
                .padding(horizontal = 8.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (state == PermissionStateTracker.GrantState.GRANTED) {
                Icon(
                    imageVector = CheckIcon,
                    contentDescription = null,
                    modifier = Modifier.size(11.dp),
                    tint = accent,
                )
                Spacer(Modifier.width(3.dp))
            }
            Text(
                text = stringResource(labelRes),
                color = accent,
                fontSize = 11.5.sp,
                fontWeight = FontWeight.SemiBold,
            )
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
        missingCount: Int,
        tokens: RosettaTheme.Tokens,
        onOpenSettings: () -> Unit,
        onDismiss: () -> Unit,
    ) {
        val allGranted = missingCount == 0
        Row(modifier = Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            if (allGranted) {
                DialogButton(
                    label = stringResource(R.string.permissions_dialog_open_settings),
                    primary = false,
                    tokens = tokens,
                    modifier = Modifier.weight(1f),
                    onClick = onOpenSettings,
                )
                Spacer(Modifier.width(10.dp))
                DialogButton(
                    label = stringResource(R.string.permissions_dialog_close),
                    primary = true,
                    tokens = tokens,
                    modifier = Modifier.weight(1f),
                    onClick = onDismiss,
                )
            } else {
                DialogButton(
                    label = stringResource(R.string.permissions_dialog_close),
                    primary = false,
                    tokens = tokens,
                    modifier = Modifier.weight(1f),
                    onClick = onDismiss,
                )
                Spacer(Modifier.width(10.dp))
                DialogButton(
                    label = stringResource(R.string.permissions_dialog_open_settings),
                    primary = true,
                    tokens = tokens,
                    modifier = Modifier.weight(1.25f),
                    onClick = onOpenSettings,
                )
            }
        }
    }

    @Composable
    private fun DialogButton(
        label: String,
        primary: Boolean,
        tokens: RosettaTheme.Tokens,
        modifier: Modifier,
        onClick: () -> Unit,
    ) {
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.lg,
                backgroundColor = if (primary) tokens.primary else tokens.surfaceSubtle,
                modifier = modifier.defaultMinSize(minHeight = 44.dp),
                borderColor = if (primary) null else tokens.border,
                onClick = onClick,
            ).padding(horizontal = 12.dp, vertical = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (primary) tokens.onPrimary else tokens.ink,
                fontSize = 14.sp,
                fontWeight = if (primary) FontWeight.SemiBold else FontWeight.Medium,
                textAlign = TextAlign.Center,
            )
        }
    }
}
