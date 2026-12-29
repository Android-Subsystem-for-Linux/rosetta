package com.github.asl.rosetta.graphics

import android.widget.FrameLayout
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorClient
import com.github.asl.rosetta.DisplayShellExtension
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.dashboard.DashboardHost
import com.github.asl.rosetta.graphics.controls.DisplayBottomSheet
import com.github.asl.rosetta.graphics.controls.DisplayExternalBanner
import com.github.asl.rosetta.graphics.controls.DisplayExternalSettingsSection
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.graphics.GraphicsControlBinder
import com.github.asl.sys.graphics.GraphicsService
import com.github.asl.sys.graphics.GraphicsSockets
import com.github.asl.sys.graphics.client.DisplayActivity
import com.github.asl.sys.graphics.client.DisplayClient
import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Activity-scoped display coordinator backing [DisplayShellActivity] in `split_graphics`. */
@ActivityScoped
class DisplayShellExtensionImpl @Inject constructor(
    private val activity: DisplayActivity,
    private val bars: WindowSystemBars,
    private val transitions: DisplayTransitionHost,
    private val prefs: DisplayPreferences,
    private val dashboardHost: DashboardHost,
    private val externalDisplayObserver: DisplayClient.ExternalDisplayObserver,
) : DisplayShellExtension {
    private data class GraphicsTarget(val containerId: String, val name: String)

    private var activeDisplay: DisplayController? = null
    private var lastOpenedTarget: GraphicsTarget? = null
    private var pendingProjectOnOpen = false
    private var dashboardSettingsOpen by mutableStateOf(false)

    init {
        activity.lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onDestroy(owner: LifecycleOwner) {
                    externalDisplayObserver.close()
                }
            },
        )
        activity.lifecycleScope.launch {
            prefs.snapshot.filterNotNull().collect { snap ->
                externalDisplayObserver.externalDisplayMode = snap.extDisplayMode
                externalDisplayObserver.autoProject = snap.extDisplayAutoProject
            }
        }
    }

    override val isTransitionBusy: Boolean get() = transitions.isBusy
    override val isExiting: Boolean get() = transitions.isExiting
    override val isCoveringEnter: Boolean get() = transitions.isCoveringEnter

    override fun syncSurfaceActive(active: Boolean) {
        activity.isDisplaySurfaceActive = active
    }

    override fun open(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) = openInternal(
        model = model,
        containerId = containerId,
        containerName = containerName,
        dark = dark,
        oled = oled,
        projectExternal = false,
    )

    override fun openImmediate(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
    ) {
        pendingProjectOnOpen = false
        rememberOpenedTarget(containerId, containerName)
        dashboardSettingsOpen = false
        transitions.dispose()
        activity.isDisplaySurfaceActive = true
        model.openDisplay(containerId, containerName, dark, oled)
    }

    override fun closeImmediate(model: MainViewModel, dashboardDark: Boolean) {
        transitions.dispose()
        pendingProjectOnOpen = false
        dashboardSettingsOpen = false
        if (model.display.value != null) {
            activeDisplay?.prepareExit()
            model.closeDisplay()
            activity.isDisplaySurfaceActive = false
            bars.applyDashboardBars(dashboardDark)
        }
    }

    override fun dispose() {
        transitions.dispose()
        pendingProjectOnOpen = false
        dashboardSettingsOpen = false
        activeDisplay = null
    }

    @Composable
    override fun Content(
        active: MainViewModel.DisplayTarget?,
        showingDisplay: Boolean,
        model: MainViewModel,
        webContainer: FrameLayout,
    ) {
        val surface by dashboardHost.surfaceState.collectAsStateWithLifecycle()
        val externalSnapshot by externalDisplayObserver.state.collectAsStateWithLifecycle()
        val prefSnapshot by prefs.snapshot.collectAsStateWithLifecycle()

        if (showingDisplay && active != null) {
            val startExternal = remember(active) { consumePendingProjectOnOpen() }
            DisplayScreen.Route(
                activity = activity,
                bars = bars,
                prefs = prefs,
                externalDisplayObserver = externalDisplayObserver,
                target = active,
                startExternalProjectionOnStart = startExternal,
                suppressHud = transitions.isExiting,
                transitionCovering = transitions.isCoveringEnter,
                onReadyToReveal = {
                    transitions.revealDisplay(
                        onMidTransition = { activeDisplay?.applyImmersiveBars() },
                    )
                },
                onRequestExit = { exitDisplay(model, webContainer) },
                onController = { activeDisplay = it },
            )
        } else {
            DashboardExternalOverlay(
                surface = surface,
                externalSnapshot = externalSnapshot,
                prefSnapshot = prefSnapshot ?: DisplayPreferences.Snapshot(),
                model = model,
            )
        }
        transitions.Content()
    }

    @Composable
    private fun DashboardExternalOverlay(
        surface: DashboardHost.BrowserSurfaceState,
        externalSnapshot: DisplayClient.ExternalDisplaySnapshot,
        prefSnapshot: DisplayPreferences.Snapshot,
        model: MainViewModel,
    ) {
        val activeContainer = rememberActiveGraphicsTarget(
            shouldProbe = surface.interactive &&
                externalSnapshot.availableDisplay != null &&
                !externalSnapshot.isYieldedToDesktop,
            displayId = externalSnapshot.availableDisplay?.displayId,
        )

        LaunchedEffect(externalSnapshot.pendingAutoProject, activeContainer, surface.interactive) {
            val target = activeContainer ?: return@LaunchedEffect
            if (surface.interactive &&
                externalSnapshot.pendingAutoProject &&
                !transitions.isBusy &&
                externalDisplayObserver.consumePendingAutoProject()
            ) {
                launchAndProject(model, target, surface)
            }
        }

        val bannerDisplay = externalSnapshot.availableDisplay
        val showBanner = surface.interactive &&
            activeContainer != null &&
            externalSnapshot.shouldShowBanner &&
            bannerDisplay != null &&
            !dashboardSettingsOpen
        if (!showBanner && !dashboardSettingsOpen) return

        RosettaTheme(dark = surface.dark, oled = surface.oled) {
            Box(Modifier.fillMaxSize()) {
                AnimatedVisibility(
                    visible = showBanner,
                    enter = slideInVertically(tween(200)) { -it } + fadeIn(tween(180)),
                    exit = slideOutVertically(tween(160)) { -it } + fadeOut(tween(140)),
                    modifier = Modifier.align(Alignment.TopCenter),
                ) {
                    if (bannerDisplay != null) {
                        DisplayExternalBanner.Content(
                            display = bannerDisplay,
                            onProject = {
                                val target = activeContainer ?: return@Content
                                launchAndProject(model, target, surface)
                            },
                            onOpenSettings = { dashboardSettingsOpen = true },
                            onDismiss = externalDisplayObserver::dismissBanner,
                        )
                    }
                }
                if (dashboardSettingsOpen) {
                    DashboardExternalSettingsSheet(
                        prefSnapshot = prefSnapshot,
                        externalSnapshot = externalSnapshot,
                        onStartProjection = activeContainer?.let { target ->
                            {
                                dashboardSettingsOpen = false
                                launchAndProject(model, target, surface)
                            }
                        },
                        onDismiss = { dashboardSettingsOpen = false },
                    )
                }
            }
        }
    }

    @Composable
    private fun rememberActiveGraphicsTarget(
        shouldProbe: Boolean,
        displayId: Int?,
    ): GraphicsTarget? {
        var activeContainer by remember { mutableStateOf<GraphicsTarget?>(null) }
        LaunchedEffect(shouldProbe, displayId) {
            if (!shouldProbe) {
                activeContainer = null
                return@LaunchedEffect
            }
            while (isActive) {
                val supervisor = (SupervisorClient.state.value as? SupervisorClient.State.Connected)
                    ?.supervisor
                activeContainer = supervisor?.let { findActiveGraphicsContainer(it) }
                delay(CONTAINER_PROBE_INTERVAL)
            }
        }
        return activeContainer
    }

    @Composable
    private fun DashboardExternalSettingsSheet(
        prefSnapshot: DisplayPreferences.Snapshot,
        externalSnapshot: DisplayClient.ExternalDisplaySnapshot,
        onStartProjection: (() -> Unit)?,
        onDismiss: () -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val (leftPad, topPad, rightPad, bottomPad) = rememberSheetEdgePadding()
        BackHandler(onBack = onDismiss)
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(tokens.scrim)
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = onDismiss,
                ),
        )
        BoxWithConstraints(
            modifier = Modifier
                .fillMaxSize()
                .absolutePadding(
                    left = leftPad,
                    top = topPad,
                    right = rightPad,
                    bottom = bottomPad,
                ),
            contentAlignment = Alignment.BottomCenter,
        ) {
            DisplayBottomSheet.Container(
                maxWidth = 520.dp,
                maxHeight = (maxHeight * 0.84f).coerceAtLeast(240.dp),
                onDismiss = onDismiss,
            ) {
                DisplayBottomSheet.SubHeader(
                    title = stringResource(R.string.display_ext_settings_title),
                    onBack = onDismiss,
                ) {
                    Box(
                        modifier = RosettaTheme.pressableSurface(
                            shape = RosettaTheme.Shapes.lg,
                            backgroundColor = tokens.primary,
                            onClick = onDismiss,
                        ).padding(horizontal = 14.dp, vertical = 7.dp),
                    ) {
                        Text(
                            text = stringResource(R.string.display_done),
                            color = tokens.onPrimary,
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
                Spacer(Modifier.height(12.dp))
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState()),
                ) {
                    DisplayExternalSettingsSection.Content(
                        prefs = prefSnapshot,
                        externalDisplay = externalSnapshot,
                        pointerCaptured = false,
                        callbacks = dashboardSettingsCallbacks(onStartProjection),
                    )
                }
            }
        }
    }

    @Composable
    private fun rememberSheetEdgePadding(): List<Dp> {
        val density = LocalDensity.current
        val layoutDirection = LocalLayoutDirection.current
        val cutout = WindowInsets.displayCutout
        val nav = WindowInsets.navigationBars
        val leftPad = with(density) {
            maxOf(
                cutout.getLeft(density, layoutDirection),
                nav.getLeft(density, layoutDirection),
            ).toDp()
        } + 12.dp
        val rightPad = with(density) {
            maxOf(
                cutout.getRight(density, layoutDirection),
                nav.getRight(density, layoutDirection),
            ).toDp()
        } + 12.dp
        val topPad = with(density) { cutout.getTop(density).toDp() } + 12.dp
        val bottomPad = with(density) {
            maxOf(cutout.getBottom(density), nav.getBottom(density)).toDp()
        } + 14.dp
        return listOf(leftPad, topPad, rightPad, bottomPad)
    }

    private fun dashboardSettingsCallbacks(
        onStartProjection: (() -> Unit)?,
    ): DisplayExternalSettingsSection.Callbacks = DisplayExternalSettingsSection.Callbacks(
        onStartProjection = onStartProjection,
        onSelectExternalMode = prefs::setExtDisplayMode,
        onSetAutoProject = prefs::setExtDisplayAutoProject,
        onSelectResolutionPreset = prefs::setExtResolutionPreset,
        onSetOledDim = prefs::setExtOledDim,
        onSetTouchpadSensitivity = prefs::setTouchpadSensitivity,
        onSetTouchpadNaturalScroll = prefs::setTouchpadNaturalScroll,
        onSetTouchpadThreeFingerMiddleDrag = prefs::setTouchpadThreeFingerMiddleDrag,
        onSelectTabletMode = prefs::setTabletMode,
        onSetTabletForceProportions = prefs::setTabletForceProportions,
        onSelectTabletAreaScale = prefs::setTabletAreaScale,
        onSetTabletLeftHanded = prefs::setTabletLeftHanded,
        onSelectExpressKeysOnLeft = prefs::setExpressKeysOnLeft,
    )

    private suspend fun findActiveGraphicsContainer(supervisor: Supervisor): GraphicsTarget? =
        withContext(Dispatchers.IO) {
            val employees = try {
                supervisor.listEmployees()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Throwable) {
                return@withContext null
            }
            var fallback: GraphicsTarget? = null
            val preferredId = lastOpenedTarget?.containerId
            for (info in employees) {
                if (info.type != GraphicsService.TYPE) continue
                val employeeName = info.name ?: continue
                val state = try {
                    val endpoint = supervisor.find(employeeName)?.endpoint ?: continue
                    GraphicsControlBinder.asClient(endpoint).state()
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Throwable) {
                    continue
                }
                if (!state.ready) continue
                val containerId = GraphicsSockets.containerIdFromEmployeeName(
                    employeeName,
                    prefixes = listOf("moby:"),
                )
                val resolvedName = lastOpenedTarget
                    ?.takeIf { it.containerId == containerId }
                    ?.name
                    ?: containerId.take(12)
                val candidate = GraphicsTarget(containerId = containerId, name = resolvedName)
                if (containerId == preferredId && state.kmsActive) return@withContext candidate
                if (state.kmsActive) {
                    fallback = candidate
                } else if (fallback == null) {
                    fallback = candidate
                }
            }
            fallback
        }

    private fun openInternal(
        model: MainViewModel,
        containerId: String,
        containerName: String,
        dark: Boolean,
        oled: Boolean,
        projectExternal: Boolean,
    ) {
        if (model.display.value != null || transitions.isBusy) return
        pendingProjectOnOpen = projectExternal
        rememberOpenedTarget(containerId, containerName)
        dashboardSettingsOpen = false
        transitions.enter(dark = dark, oled = oled) {
            activity.isDisplaySurfaceActive = true
            model.openDisplay(containerId, containerName, dark, oled)
        }
    }

    private fun launchAndProject(
        model: MainViewModel,
        target: GraphicsTarget,
        surface: DashboardHost.BrowserSurfaceState,
    ) = openInternal(
        model = model,
        containerId = target.containerId,
        containerName = target.name,
        dark = surface.dark,
        oled = surface.oled,
        projectExternal = true,
    )

    private fun consumePendingProjectOnOpen(): Boolean {
        val flag = pendingProjectOnOpen
        pendingProjectOnOpen = false
        return flag
    }

    private fun rememberOpenedTarget(containerId: String, containerName: String) {
        lastOpenedTarget = GraphicsTarget(
            containerId = containerId,
            name = containerName.ifBlank { containerId.take(12) },
        )
    }

    private fun exitDisplay(model: MainViewModel, webContainer: FrameLayout) {
        if (model.display.value == null) return
        transitions.exit(
            dashboardContainer = webContainer,
            onPrepareExit = { activeDisplay?.prepareExit() },
            onCommitClose = {
                model.closeDisplay()
                activity.isDisplaySurfaceActive = false
            },
        )
    }

    private companion object {
        val CONTAINER_PROBE_INTERVAL = 2.seconds
    }
}
