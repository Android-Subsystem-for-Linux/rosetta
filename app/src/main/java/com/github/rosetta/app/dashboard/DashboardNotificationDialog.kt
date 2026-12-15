package com.github.rosetta.app.dashboard

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import com.github.rosetta.app.MainViewModel
import com.github.rosetta.app.R
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.app.ui.theme.RosettaTheme.elevatedSurface
import com.github.rosetta.worker.SupervisorService
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Running-status notification permission explainer matching the active dashboard color scheme. */
internal object DashboardNotificationDialog {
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

    @Composable
    fun Offer(activity: ComponentActivity, model: MainViewModel, dark: Boolean, oled: Boolean) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val permission = Manifest.permission.POST_NOTIFICATIONS
        var visible by rememberSaveable { mutableStateOf(false) }
        val launcher = rememberLauncherForActivityResult(
            ActivityResultContracts.RequestPermission(),
        ) { granted ->
            if (granted) {
                activity.lifecycleScope.launch {
                    activity.lifecycle.withResumed {
                        activity.startForegroundService(
                            Intent(activity, SupervisorService::class.java),
                        )
                    }
                }
            }
        }
        LaunchedEffect(model) {
            activity.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                if (visible || !model.shouldOfferNotifications()) return@repeatOnLifecycle
                delay(3.seconds)
                if (activity.checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
                    visible = true
                }
            }
        }
        if (visible) {
            Content(
                dark = dark,
                oled = oled,
                onAllow = {
                    visible = false
                    model.notificationPromptShown()
                    launcher.launch(permission)
                },
                onSkip = {
                    visible = false
                    model.notificationPromptShown()
                },
            )
        }
    }

    @Composable
    private fun Content(dark: Boolean, oled: Boolean, onAllow: () -> Unit, onSkip: () -> Unit) {
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            val cardShape = RosettaTheme.Shapes.xxl
            val buttonShape = RosettaTheme.Shapes.lg

            Dialog(onDismissRequest = onSkip) {
                Column(
                    modifier = Modifier
                        .widthIn(max = 368.dp)
                        .elevatedSurface(
                            shape = cardShape,
                            backgroundColor = tokens.card,
                            borderColor = tokens.borderStrong,
                            topHighlightColor = tokens.topHighlight,
                            elevation = 16.dp,
                        )
                        .verticalScroll(rememberScrollState())
                        .padding(24.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(42.dp)
                            .background(tokens.primarySoft, RosettaTheme.Shapes.lg)
                            .border(
                                1.dp,
                                tokens.primary.copy(alpha = 0.24f),
                                RosettaTheme.Shapes.lg,
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = BellIcon,
                            contentDescription = null,
                            tint = tokens.primary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                    Spacer(Modifier.height(16.dp))
                    Text(
                        text = stringResource(R.string.notification_permission_title),
                        color = tokens.ink,
                        fontSize = 19.sp,
                        lineHeight = 25.sp,
                        letterSpacing = (-0.015).em,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.widthIn(max = 320.dp),
                    )
                    Spacer(Modifier.height(8.dp))
                    Text(
                        text = stringResource(R.string.notification_permission_message),
                        color = tokens.inkMuted,
                        fontSize = 14.sp,
                        lineHeight = 21.sp,
                        modifier = Modifier.widthIn(max = 320.dp),
                    )
                    Spacer(Modifier.height(22.dp))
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
                                text = stringResource(R.string.notification_permission_skip),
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
                                backgroundColor = tokens.primary,
                                modifier = Modifier
                                    .weight(1.45f)
                                    .defaultMinSize(minHeight = 44.dp),
                                onClick = onAllow,
                            ).padding(horizontal = 12.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(R.string.notification_permission_allow),
                                color = tokens.onPrimary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.SemiBold,
                                textAlign = TextAlign.Center,
                            )
                        }
                    }
                }
            }
        }
    }
}
