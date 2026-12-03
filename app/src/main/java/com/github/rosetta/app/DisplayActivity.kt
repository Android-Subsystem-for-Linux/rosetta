package com.github.rosetta.app

import android.annotation.SuppressLint
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.ActivityInfo
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.RemoteException
import android.os.SystemClock
import android.util.Log
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.arch.ISupervisor
import com.github.rosetta.arch.SupervisorService
import com.github.rosetta.displaysys.DisplayClipboardSync
import com.github.rosetta.displaysys.DisplayImeView
import com.github.rosetta.displaysys.DisplayInputBridge
import com.github.rosetta.displaysys.DisplayState
import com.github.rosetta.displaysys.IDisplay
import com.github.rosetta.displaysys.IDisplayListener
import com.github.rosetta.displaysys.LinuxInputCodec
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.roundToInt
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Full-screen hardware Wayland display surface for a single Rosetta container.
 * Uses [Context.BIND_IMPORTANT] to keep the container and its `DisplayRole` in Android's top-app
 * scheduling group and detaches the `ANativeWindow` synchronously before `surfaceDestroyed` returns.
 */
class DisplayActivity : ComponentActivity() {
    private lateinit var containerId: String
    private lateinit var surfaceView: SurfaceView
    private lateinit var imeView: DisplayImeView
    private lateinit var controls: DisplayOverlayControls
    private lateinit var inputBridge: DisplayInputBridge
    private lateinit var clipboardSync: DisplayClipboardSync

    private var supervisor: ISupervisor? = null
    private var supervisorBound = false
    private var connectJob: Job? = null

    @Volatile
    private var displayEndpoint: IDisplay? = null

    @Volatile
    private var guestImeActive = false

    private var activeGeneration = -1L
    private var lastSurface: Surface? = null
    private var lastSurfaceW = 0
    private var lastSurfaceH = 0
    private var configuredScale = 1.0f

    private val supervisorConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            supervisor = ISupervisor.Stub.asInterface(service)
            startDisplayDiscovery()
        }

        override fun onServiceDisconnected(name: ComponentName) {
            supervisor = null
            detachDisplayEndpoint()
        }
    }

    private val displayListener = object : IDisplayListener.Stub() {
        override fun onStateChanged(state: DisplayState) {
            guestImeActive = state.imeActive
            runOnUiThread { controls.updateState(state) }
        }

        override fun onClipboardChanged(mimeType: String, data: ByteArray) {
            runOnUiThread { clipboardSync.onGuestClipboardChanged(mimeType, data) }
        }

        override fun onPointerLockChanged(locked: Boolean) {
            runOnUiThread {
                if (locked) {
                    surfaceView.requestFocus()
                    surfaceView.requestPointerCapture()
                } else {
                    surfaceView.releasePointerCapture()
                }
            }
        }

        override fun onImeStateChanged(
            active: Boolean,
            cursorX: Int,
            cursorY: Int,
            cursorWidth: Int,
            cursorHeight: Int,
        ) {
            guestImeActive = active
        }
    }

    private val surfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) {
            lastSurface = holder.surface
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            lastSurface = holder.surface
            lastSurfaceW = width
            lastSurfaceH = height
            inputBridge.viewWidth = width.coerceAtLeast(1)
            inputBridge.viewHeight = height.coerceAtLeast(1)
            attachCurrentSurface()
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            val gen = activeGeneration
            activeGeneration = -1L
            lastSurface = null
            if (gen >= 0L) {
                try {
                    displayEndpoint?.detachSurface(gen)
                } catch (error: RemoteException) {
                    Log.w(TAG, "detachSurface failed on surfaceDestroyed", error)
                }
            }
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        containerId = intent.getStringExtra(EXTRA_CONTAINER_ID).orEmpty()
        if (containerId.isBlank()) {
            finish()
            return
        }
        val dark = intent.getBooleanExtra(EXTRA_DARK, true)
        val oled = intent.getBooleanExtra(EXTRA_OLED, false)

        val barStyle = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = barStyle, navigationBarStyle = barStyle)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        configureImmersiveBars()

        inputBridge = DisplayInputBridge { payload ->
            try {
                displayEndpoint?.sendInputEvents(payload)
            } catch (_: RemoteException) {
            }
        }
        clipboardSync = DisplayClipboardSync(this) { mime, bytes ->
            try {
                displayEndpoint?.setClipboard(mime, bytes)
            } catch (_: RemoteException) {
            }
        }

        controls = DisplayOverlayControls(this, dark, oled, createOverlayCallbacks())
        surfaceView = buildSurfaceView()
        imeView = DisplayImeView(this).apply { sink = createImeSink() }
        setContentView(buildRootLayout())

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (!controls.collapseOverlayIfOpen()) {
                        finish()
                    }
                }
            },
        )
        bindSupervisor()
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun buildSurfaceView(): SurfaceView = SurfaceView(this).apply {
        isFocusable = true
        isFocusableInTouchMode = true
        holder.addCallback(surfaceCallback)
        setOnTouchListener { _, event -> inputBridge.onTouchEvent(event) }
        setOnGenericMotionListener { _, event -> inputBridge.onGenericMotionEvent(event) }
        setOnCapturedPointerListener { _, event -> inputBridge.onCapturedPointerEvent(event) }
    }

    private fun buildRootLayout(): FrameLayout = FrameLayout(this).apply {
        setBackgroundColor(controls.canvasColor)
        addView(imeView, FrameLayout.LayoutParams(1, 1))
        addView(
            surfaceView,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )
        addView(
            controls.root,
            FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
            ),
        )
        ViewCompat.setOnApplyWindowInsetsListener(this) { _, insets ->
            val safe = insets.getInsets(
                WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime(),
            )
            controls.setSafeInsets(safe)
            insets
        }
    }

    override fun onResume() {
        super.onResume()
        configureImmersiveBars()
        clipboardSync.start()
        if (lastSurface != null && displayEndpoint != null && activeGeneration < 0L) {
            attachCurrentSurface()
        }
    }

    override fun onPause() {
        clipboardSync.stop()
        inputBridge.releaseAll()
        surfaceView.releasePointerCapture()
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            configureImmersiveBars()
        } else {
            inputBridge.releaseAll()
        }
    }

    // Activity.dispatchKeyEvent is public framework API; androidx.core marks its override restricted.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK &&
            (event.source and android.view.InputDevice.SOURCE_MOUSE) != 0
        ) {
            return true
        }
        if (event.keyCode == KeyEvent.KEYCODE_VOLUME_UP ||
            event.keyCode == KeyEvent.KEYCODE_VOLUME_DOWN ||
            event.keyCode == KeyEvent.KEYCODE_BACK
        ) {
            return super.dispatchKeyEvent(event)
        }
        if (inputBridge.onKeyEvent(event)) {
            controls.refreshStickyModifiers(inputBridge::isStickyModifierActive)
            return true
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onDestroy() {
        connectJob?.cancel()
        connectJob = null
        detachDisplayEndpoint()
        if (supervisorBound) {
            supervisorBound = false
            runCatching { unbindService(supervisorConnection) }
        }
        super.onDestroy()
    }

    private fun bindSupervisor() {
        val intent = Intent(this, SupervisorService::class.java)
        val flags = Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT
        supervisorBound = bindService(intent, supervisorConnection, flags)
        if (!supervisorBound) {
            controls.setConnecting(true, getString(R.string.display_unavailable))
        }
    }

    private fun startDisplayDiscovery() {
        connectJob?.cancel()
        connectJob = lifecycleScope.launch {
            val found = withContext(Dispatchers.IO) { findDisplayWithRetry() }
            if (found == null) {
                controls.setConnecting(true, getString(R.string.display_unavailable))
                return@launch
            }
            displayEndpoint = found
            try {
                found.registerListener(displayListener)
                val initial = found.state()
                controls.updateState(initial)
                if (lastSurface != null && lastSurfaceW > 0 && lastSurfaceH > 0) {
                    attachCurrentSurface()
                }
            } catch (error: RemoteException) {
                Log.w(TAG, "Display endpoint disconnected during attach", error)
                controls.setConnecting(true, getString(R.string.display_unavailable))
            }
        }
    }

    private suspend fun findDisplayWithRetry(): IDisplay? {
        val sup = supervisor ?: return null
        val candidates = listOf("display:moby:$containerId", "display:$containerId")
        repeat(DISCOVERY_ATTEMPTS) {
            for (name in candidates) {
                val worker = runCatching { sup.find(name) }.getOrNull()
                if (worker?.endpoint != null) {
                    return IDisplay.Stub.asInterface(worker.endpoint)
                }
            }
            delay(DISCOVERY_POLL)
        }
        return null
    }

    private fun detachDisplayEndpoint() {
        val current = displayEndpoint
        displayEndpoint = null
        if (current != null) {
            runCatching { current.unregisterListener(displayListener) }
            val gen = activeGeneration
            activeGeneration = -1L
            if (gen >= 0L) {
                runCatching { current.detachSurface(gen) }
            }
        }
    }

    private fun attachCurrentSurface() {
        val surface = lastSurface ?: return
        val endpoint = displayEndpoint ?: return
        val width = lastSurfaceW
        val height = lastSurfaceH
        if (!surface.isValid || width <= 0 || height <= 0) return
        val gen = surfaceGeneration.incrementAndGet()
        activeGeneration = gen
        val refreshMhz = displayRefreshMhz()
        val scale = configuredScale
        lifecycleScope.launch(Dispatchers.IO) {
            try {
                endpoint.attachSurface(surface, width, height, refreshMhz, scale, gen)
            } catch (error: RemoteException) {
                Log.w(TAG, "attachSurface failed", error)
            }
        }
    }

    private fun displayRefreshMhz(): Int {
        val hz = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            display?.refreshRate ?: 60f
        } else {
            @Suppress("DEPRECATION")
            windowManager.defaultDisplay?.refreshRate ?: 60f
        }
        return (hz * 1000f).roundToInt().coerceIn(30_000, 240_000)
    }

    private fun configureImmersiveBars() {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }

    private fun createImeSink() = object : DisplayImeView.Sink {
        override val isGuestImeActive: Boolean get() = guestImeActive

        override fun sendImeCommit(
            preeditText: String,
            commitText: String,
            clearPreedit: Boolean,
            deleteBefore: Int,
            deleteAfter: Int,
        ) {
            try {
                displayEndpoint?.sendImeCommit(
                    preeditText,
                    commitText,
                    clearPreedit,
                    deleteBefore,
                    deleteAfter,
                )
            } catch (_: RemoteException) {
            }
        }

        override fun sendAsciiFallback(text: CharSequence) = inputBridge.sendAsciiText(text)

        override fun sendKeyEvent(event: KeyEvent): Boolean = inputBridge.onKeyEvent(event)
    }

    private fun createOverlayCallbacks() = object : DisplayOverlayControls.Callbacks {
        override fun onToggleTouchMode(): DisplayInputBridge.TouchMode {
            val next = if (inputBridge.touchMode == DisplayInputBridge.TouchMode.DIRECT) {
                DisplayInputBridge.TouchMode.TOUCHPAD
            } else {
                DisplayInputBridge.TouchMode.DIRECT
            }
            inputBridge.touchMode = next
            return next
        }

        override fun onToggleKeyboard(show: Boolean) {
            if (show) imeView.showSoftKeyboard() else imeView.hideSoftKeyboard()
        }

        override fun onScaleSelected(scale: Float) {
            configuredScale = scale
            attachCurrentSurface()
        }

        override fun onSensitivitySelected(sensitivity: Float) {
            inputBridge.touchpadSensitivity = sensitivity
        }

        override fun onOrientationSelected(mode: DisplayOverlayControls.OrientationMode) {
            requestedOrientation = when (mode) {
                DisplayOverlayControls.OrientationMode.AUTO ->
                    ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED

                DisplayOverlayControls.OrientationMode.LANDSCAPE ->
                    ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE

                DisplayOverlayControls.OrientationMode.PORTRAIT ->
                    ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            }
        }

        override fun onSendKeyTap(evdevCode: Int) = inputBridge.sendKeyTap(evdevCode)

        override fun onToggleStickyModifier(evdevCode: Int): Boolean =
            inputBridge.toggleStickyModifier(evdevCode)

        override fun onSendCombo(vararg evdevCodes: Int) {
            val batch = LinuxInputCodec.Batch(evdevCodes.size * 2 + 2)
            for (code in evdevCodes) batch.add(LinuxInputCodec.EV_KEY, code, 1).syn()
            for (code in evdevCodes.reversed()) batch.add(LinuxInputCodec.EV_KEY, code, 0).syn()
            try {
                displayEndpoint?.sendInputEvents(batch.toByteArray())
            } catch (_: RemoteException) {
            }
        }

        override fun onClose() = finish()
    }

    companion object {
        private const val TAG = "DisplayActivity"
        private const val EXTRA_CONTAINER_ID = "container_id"
        private const val EXTRA_CONTAINER_NAME = "container_name"
        private const val EXTRA_DARK = "dark"
        private const val EXTRA_OLED = "oled"
        private const val DISCOVERY_ATTEMPTS = 40
        private val DISCOVERY_POLL = 100.milliseconds
        private val surfaceGeneration = AtomicLong(SystemClock.elapsedRealtimeNanos())

        fun createIntent(
            context: Context,
            containerId: String,
            containerName: String,
            dark: Boolean,
            oled: Boolean,
        ): Intent = Intent(context, DisplayActivity::class.java)
            .putExtra(EXTRA_CONTAINER_ID, containerId)
            .putExtra(EXTRA_CONTAINER_NAME, containerName)
            .putExtra(EXTRA_DARK, dark)
            .putExtra(EXTRA_OLED, oled)
    }
}
