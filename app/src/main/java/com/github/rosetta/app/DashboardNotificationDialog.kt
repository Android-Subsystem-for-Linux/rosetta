package com.github.rosetta.app

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog

/** Running-status notification permission explainer matching the active dashboard color scheme. */
internal object DashboardNotificationDialog {
    private val CardShape = RoundedCornerShape(24.dp)
    private val ButtonShape = RoundedCornerShape(20.dp)

    @Composable
    fun Content(dark: Boolean, onAllow: () -> Unit, onSkip: () -> Unit) {
        RosettaTheme(dark = dark) {
            val tokens = RosettaTheme.tokens
            Dialog(onDismissRequest = onSkip) {
                Column(
                    modifier = Modifier
                        .widthIn(max = 368.dp)
                        .background(tokens.card, CardShape)
                        .border(1.dp, tokens.border, CardShape)
                        .verticalScroll(rememberScrollState())
                        .padding(24.dp),
                ) {
                    Text(
                        text = stringResource(R.string.notification_permission_title),
                        color = tokens.ink,
                        fontSize = 20.sp,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.widthIn(max = 320.dp),
                    )
                    Spacer(Modifier.height(12.dp))
                    Text(
                        text = stringResource(R.string.notification_permission_message),
                        color = tokens.inkMuted,
                        fontSize = 15.sp,
                        lineHeight = 21.sp,
                        modifier = Modifier.widthIn(max = 320.dp),
                    )
                    Spacer(Modifier.height(24.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .defaultMinSize(minHeight = 48.dp)
                                .clip(ButtonShape)
                                .clickable(onClick = onSkip)
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(R.string.notification_permission_skip),
                                color = tokens.primary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                textAlign = TextAlign.Center,
                            )
                        }
                        Spacer(Modifier.width(8.dp))
                        Box(
                            modifier = Modifier
                                .weight(1.5f)
                                .defaultMinSize(minHeight = 48.dp)
                                .clip(ButtonShape)
                                .background(tokens.primary)
                                .clickable(onClick = onAllow)
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = stringResource(R.string.notification_permission_allow),
                                color = tokens.onPrimary,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                textAlign = TextAlign.Center,
                            )
                        }
                    }
                }
            }
        }
    }
}
