package com.github.asl.rosetta.dashboard

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import android.util.Log
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.DrawableRes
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
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.fragment.app.Fragment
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
 * Live runtime-permission overview dialog driven by framework
 * [com.github.asl.foundation.os.RuntimePermission] SPI contributors. Displays every applicable
 * permission and its current Android grant state, delegating all granting and revocation to
 * Android's native permission prompts and System Settings.
 */
internal object DashboardPermissionsDialog {
    private const val TAG = "DashboardPermissions"

    private data class Presentation(
        @param:DrawableRes val iconRes: Int,
        @param:StringRes val titleRes: Int,
        @param:StringRes val descriptionRes: Int,
    )

    private data class RowEntry(val item: PermissionStateTracker.Item, val ui: Presentation)

    // Keyed by contributor ID strings so optional runtime modules remain decoupled from app code.
    private val Presentations = mapOf(
        "notifications" to Presentation(
            R.drawable.ic_permission_notifications,
            R.string.permission_notifications_title,
            R.string.permission_notifications_message,
        ),
        "bluetooth" to Presentation(
            R.drawable.ic_permission_bluetooth,
            R.string.permission_bluetooth_title,
            R.string.permission_bluetooth_message,
        ),
        "microphone" to Presentation(
            R.drawable.ic_permission_microphone,
            R.string.permission_microphone_title,
            R.string.permission_microphone_message,
        ),
        "camera" to Presentation(
            R.drawable.ic_permission_camera,
            R.string.permission_camera_title,
            R.string.permission_camera_message,
        ),
    )

    @Composable
    fun Host(
        fragment: Fragment,
        model: MainViewModel,
        interactive: Boolean,
        dark: Boolean,
        oled: Boolean,
    ) {
        val items by model.permissionItems.collectAsStateWithLifecycle()
        val visible by model.permissionsDialogVisible.collectAsStateWithLifecycle()
        val lifecycleOwner = fragment.viewLifecycleOwner

        val launcher = rememberLauncherForActivityResult(
            ActivityResultContracts.RequestMultiplePermissions(),
        ) { results ->
            lifecycleOwner.lifecycleScope.launch {
                model.onPermissionRequestResult(
                    context = fragment.requireContext(),
                    lifecycle = lifecycleOwner.lifecycle,
                    shouldShowRationale = fragment::shouldShowRequestPermissionRationale,
                    results = results,
                )
            }
        }

        // Re-inspect live OS permission state whenever the Fragment resumes (including returns
        // from Android System Settings) so newly granted capabilities synchronize immediately.
        LaunchedEffect(fragment, lifecycleOwner, model) {
            lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                model.refreshPermissions(
                    context = fragment.requireContext(),
                    lifecycle = lifecycleOwner.lifecycle,
                    shouldShowRationale = fragment::shouldShowRequestPermissionRationale,
                )
            }
        }

        LaunchedEffect(fragment, lifecycleOwner, model, visible) {
            if (visible) {
                model.refreshPermissions(
                    context = fragment.requireContext(),
                    lifecycle = lifecycleOwner.lifecycle,
                    shouldShowRationale = fragment::shouldShowRequestPermissionRationale,
                )
            }
        }

        LaunchedEffect(fragment, lifecycleOwner, model, interactive) {
            if (!interactive || model.hasEvaluatedAutoOffer) return@LaunchedEffect
            lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                if (model.hasEvaluatedAutoOffer) return@repeatOnLifecycle
                delay(3.seconds)
                model.evaluateAutoOpenPermissions(
                    context = fragment.requireContext(),
                    lifecycle = lifecycleOwner.lifecycle,
                    shouldShowRationale = fragment::shouldShowRequestPermissionRationale,
                )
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

                    PermissionStateTracker.GrantState.NEEDS_SETTINGS -> openAppSettings(fragment)
                }
            },
            onOpenSettings = { openAppSettings(fragment) },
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

    private fun openAppSettings(fragment: Fragment) {
        val context = fragment.requireContext()
        val intent = Intent(
            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.fromParts("package", context.packageName, null),
        )
        try {
            fragment.startActivity(intent)
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "Unable to open Android application settings", error)
        }
    }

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
                iconRes = R.drawable.ic_permission_shield,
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
                iconRes = entry.ui.iconRes,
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
                    painter = painterResource(R.drawable.ic_permission_chevron_right),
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
                    painter = painterResource(R.drawable.ic_permission_check),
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
        @DrawableRes iconRes: Int,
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
            Icon(painterResource(iconRes), null, Modifier.size(iconSize), tint = tint)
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
