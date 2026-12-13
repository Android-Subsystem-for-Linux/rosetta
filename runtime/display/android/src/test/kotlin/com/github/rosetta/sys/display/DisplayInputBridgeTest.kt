package com.github.rosetta.sys.display

import android.view.MotionEvent
import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DisplayInputBridgeTest {
    private data class DecodedEvent(
        val deviceIdx: Int,
        val type: Int,
        val code: Int,
        val value: Int,
    )

    private class Harness(
        mode: DisplayInputBridge.TouchMode = DisplayInputBridge.TouchMode.TOUCHPAD,
    ) {
        val emitted = mutableListOf<DecodedEvent>()
        var lastZoom = 1.0f
        var lastPanX = 0.0f
        var lastPanY = 0.0f
        var threeFingerCount = 0
        var lastFeedback: DisplayInputBridge.GestureFeedback? = null
        var pendingLongPress: (() -> Unit)? = null

        val bridge = DisplayInputBridge(
            emit = { raw -> decodePacket(raw, emitted) },
            callbacks = object : DisplayInputBridge.Callbacks {
                override fun onViewportChanged(zoom: Float, panX: Float, panY: Float) {
                    lastZoom = zoom
                    lastPanX = panX
                    lastPanY = panY
                }

                override fun onThreeFingerTap() {
                    threeFingerCount++
                }

                override fun onGestureFeedback(feedback: DisplayInputBridge.GestureFeedback) {
                    lastFeedback = feedback
                }

                override fun onScheduleLongPress(delayMs: Long, action: () -> Unit) {
                    pendingLongPress = action
                }

                override fun onCancelLongPress() {
                    pendingLongPress = null
                }
            },
            clockMs = { 1_000L },
        ).apply {
            touchMode = mode
            density = 2.0f
            viewWidth = 1000
            viewHeight = 2000
        }

        fun frame(action: Int, timeMs: Long, vararg pts: Pair<Float, Float>, index: Int = 0) {
            val arr = Array(pts.size) { i ->
                DisplayPointerGestureRecognizer.TouchPoint(i, pts[i].first, pts[i].second)
            }
            bridge.processTouchFrame(action, index, timeMs, arr)
        }
    }

    private companion object {
        fun decodePacket(raw: ByteArray, out: MutableList<DecodedEvent>) {
            assertTrue(
                "packet too short: ${raw.size}",
                raw.size >= LinuxInputCodec.PACKET_HEADER_BYTES,
            )
            val buf = ByteBuffer.wrap(raw).order(ByteOrder.LITTLE_ENDIAN)
            val devIdx = buf.get().toInt() and 0xff
            val count = buf.get().toInt() and 0xff
            buf.short
            assertEquals(
                LinuxInputCodec.PACKET_HEADER_BYTES + count * LinuxInputCodec.EVENT_SIZE_BYTES,
                raw.size,
            )
            repeat(count) {
                buf.long
                buf.long
                val type = buf.short.toInt() and 0xffff
                val code = buf.short.toInt() and 0xffff
                val value = buf.int
                if (type != LinuxInputCodec.EV_SYN) {
                    out += DecodedEvent(devIdx, type, code, value)
                }
            }
        }
    }

    @Test
    fun defaultTouchModeIsMultitouchAndEmitsTypeBAndSingleTouchFallback() {
        val emitted = mutableListOf<DecodedEvent>()
        val bridge = DisplayInputBridge(
            emit = { raw -> decodePacket(raw, emitted) },
            clockMs = { 1_000L },
        ).apply {
            viewWidth = 1000
            viewHeight = 2000
        }
        assertEquals(DisplayInputBridge.TouchMode.MULTITOUCH, bridge.touchMode)

        bridge.processTouchFrame(
            MotionEvent.ACTION_DOWN,
            0,
            100L,
            arrayOf(DisplayPointerGestureRecognizer.TouchPoint(0, 500f, 1000f)),
        )
        assertTrue(emitted.all { it.deviceIdx == LinuxInputCodec.DEV_TOUCH })
        assertTrue(emitted.any { it.code == LinuxInputCodec.ABS_MT_TRACKING_ID && it.value > 0 })
        assertTrue(emitted.any { it.code == LinuxInputCodec.BTN_TOUCH && it.value == 1 })
        assertTrue(emitted.any { it.code == LinuxInputCodec.ABS_X })
        assertTrue(emitted.any { it.code == LinuxInputCodec.ABS_Y })

        emitted.clear()
        bridge.processTouchFrame(MotionEvent.ACTION_CANCEL, 0, 120L, emptyArray())
        assertTrue(emitted.any { it.code == LinuxInputCodec.ABS_MT_TRACKING_ID && it.value == -1 })
        assertTrue(emitted.any { it.code == LinuxInputCodec.BTN_TOUCH && it.value == 0 })
    }

    @Test
    fun tapFreezesCursorInsideSlopAndEmitsCleanLeftClick() {
        val h = Harness()
        h.frame(MotionEvent.ACTION_DOWN, 100L, 500f to 500f)
        // Small 6dp jitter (12px at density=2.0) must not nudge cursor before click.
        h.frame(MotionEvent.ACTION_MOVE, 130L, 512f to 506f)
        assertTrue(h.emitted.isEmpty())
        h.frame(MotionEvent.ACTION_UP, 160L, 512f to 506f)
        assertEquals(
            listOf(
                DecodedEvent(
                    LinuxInputCodec.DEV_REL_MOUSE,
                    LinuxInputCodec.EV_KEY,
                    LinuxInputCodec.BTN_LEFT,
                    1,
                ),
                DecodedEvent(
                    LinuxInputCodec.DEV_REL_MOUSE,
                    LinuxInputCodec.EV_KEY,
                    LinuxInputCodec.BTN_LEFT,
                    0,
                ),
            ),
            h.emitted,
        )
    }

    @Test
    fun subPixelSlowDragAccumulatesWithoutDroppingMotion() {
        val h = Harness()
        h.frame(MotionEvent.ACTION_DOWN, 100L, 100f to 100f)
        // Exit 10dp slop (20px).
        h.frame(MotionEvent.ACTION_MOVE, 120L, 130f to 100f)
        h.emitted.clear()
        // Eight tiny 0.5px steps accumulate into at least one emitted REL_X step.
        var x = 130f
        var t = 140L
        repeat(8) {
            x += 0.5f
            t += 20L
            h.frame(MotionEvent.ACTION_MOVE, t, x to 100f)
        }
        val totalRelX = h.emitted
            .filter {
                it.deviceIdx == LinuxInputCodec.DEV_REL_MOUSE &&
                    it.type == LinuxInputCodec.EV_REL &&
                    it.code == LinuxInputCodec.REL_X
            }
            .sumOf { it.value }
        assertTrue("Expected positive accumulated REL_X, got $totalRelX", totalRelX >= 2)
    }

    @Test
    fun twoFingerScrollLocksUntilAllFingersLiftAndPreventsCursorJump() {
        val h = Harness()
        h.frame(MotionEvent.ACTION_DOWN, 100L, 400f to 800f)
        h.frame(MotionEvent.ACTION_POINTER_DOWN, 110L, 400f to 800f, 600f to 800f, index = 1)
        // Move both fingers up by 80px to enter TWO_SCROLLING and emit scroll.
        h.frame(MotionEvent.ACTION_MOVE, 140L, 400f to 760f, 600f to 760f)
        h.frame(MotionEvent.ACTION_MOVE, 170L, 400f to 700f, 600f to 700f)
        assertTrue(
            h.emitted.any {
                it.deviceIdx == LinuxInputCodec.DEV_REL_MOUSE &&
                    it.type == LinuxInputCodec.EV_REL &&
                    it.code == LinuxInputCodec.REL_WHEEL_HI_RES
            },
        )

        h.emitted.clear()
        // Lift second finger and move remaining first finger: must NOT emit cursor REL_X/Y or clicks!
        h.frame(MotionEvent.ACTION_POINTER_UP, 190L, 400f to 700f, 600f to 700f, index = 1)
        h.frame(MotionEvent.ACTION_MOVE, 210L, 460f to 740f)
        h.frame(MotionEvent.ACTION_UP, 230L, 460f to 740f)
        assertTrue(
            "Expected no stray cursor/click events after scroll release, got ${h.emitted}",
            h.emitted.isEmpty(),
        )
    }

    @Test
    fun twoFingerTapAndLongPressEmitRightClick() {
        val h = Harness()
        h.frame(MotionEvent.ACTION_DOWN, 100L, 400f to 800f)
        h.frame(MotionEvent.ACTION_POINTER_DOWN, 120L, 400f to 800f, 520f to 800f, index = 1)
        h.frame(MotionEvent.ACTION_POINTER_UP, 180L, 400f to 800f, 520f to 800f, index = 1)
        h.frame(MotionEvent.ACTION_UP, 200L, 400f to 800f)
        assertEquals(
            listOf(
                DecodedEvent(
                    LinuxInputCodec.DEV_REL_MOUSE,
                    LinuxInputCodec.EV_KEY,
                    LinuxInputCodec.BTN_RIGHT,
                    1,
                ),
                DecodedEvent(
                    LinuxInputCodec.DEV_REL_MOUSE,
                    LinuxInputCodec.EV_KEY,
                    LinuxInputCodec.BTN_RIGHT,
                    0,
                ),
            ),
            h.emitted,
        )

        h.emitted.clear()
        h.frame(MotionEvent.ACTION_DOWN, 500L, 300f to 300f)
        h.pendingLongPress?.invoke()
        assertEquals(DisplayInputBridge.GestureFeedback.RIGHT_CLICK, h.lastFeedback)
        assertEquals(2, h.emitted.size)
        assertEquals(LinuxInputCodec.BTN_RIGHT, h.emitted[0].code)
    }

    @Test
    fun pinchZoomsAroundFocalPointAndMapsTouchPointerCoordinates() {
        val h = Harness(DisplayInputBridge.TouchMode.TOUCH_POINTER)
        // Two fingers centered at (500, 1000) with initial span 200px.
        h.frame(MotionEvent.ACTION_DOWN, 100L, 400f to 1000f)
        h.frame(MotionEvent.ACTION_POINTER_DOWN, 110L, 400f to 1000f, 600f to 1000f, index = 1)
        // Expand span past pinch slop (28px at density=2) to enter TWO_ZOOMING, then double span -> ~2x zoom.
        h.frame(MotionEvent.ACTION_MOVE, 130L, 380f to 1000f, 620f to 1000f)
        h.frame(MotionEvent.ACTION_MOVE, 160L, 260f to 1000f, 740f to 1000f)
        h.frame(MotionEvent.ACTION_POINTER_UP, 180L, 260f to 1000f, 740f to 1000f, index = 1)
        h.frame(MotionEvent.ACTION_UP, 200L, 260f to 1000f)

        assertTrue("Expected zoom >= 1.9, got ${h.lastZoom}", h.lastZoom >= 1.9f)
        assertTrue(
            "Expected centered panX near 0.25, got ${h.lastPanX}",
            h.lastPanX in 0.20f..0.30f,
        )

        // Tap top-left corner (0, 0) while zoomed: desktop ABS_X must map to viewportPanX on DEV_ABS_MOUSE.
        h.emitted.clear()
        h.frame(MotionEvent.ACTION_DOWN, 400L, 0f to 0f)
        h.frame(MotionEvent.ACTION_UP, 450L, 0f to 0f)
        val absX = h.emitted.first {
            it.deviceIdx == LinuxInputCodec.DEV_ABS_MOUSE &&
                it.type == LinuxInputCodec.EV_ABS &&
                it.code == LinuxInputCodec.ABS_X
        }.value
        val expectedX = (h.lastPanX * LinuxInputCodec.ABS_MAX).toInt()
        assertTrue(
            "Expected mapped ABS_X near $expectedX, got $absX",
            kotlin.math.abs(absX - expectedX) <= 2,
        )
    }

    @Test
    fun distantSecondTapDoesNotTriggerDoubleTapDrag() {
        val h = Harness()
        h.frame(MotionEvent.ACTION_DOWN, 100L, 100f to 100f)
        h.frame(MotionEvent.ACTION_UP, 150L, 100f to 100f)
        h.emitted.clear()
        h.frame(MotionEvent.ACTION_DOWN, 250L, 600f to 600f)
        assertTrue(h.emitted.isEmpty())
        assertFalse(h.bridge.isDragLocked)
    }

    @Test
    fun threeFingerTapTriggersKeyboardCallback() {
        val h = Harness()
        h.frame(MotionEvent.ACTION_DOWN, 100L, 200f to 500f)
        h.frame(MotionEvent.ACTION_POINTER_DOWN, 110L, 200f to 500f, 400f to 500f, index = 1)
        h.frame(
            MotionEvent.ACTION_POINTER_DOWN,
            120L,
            200f to 500f,
            400f to 500f,
            600f to 500f,
            index = 2,
        )
        h.frame(
            MotionEvent.ACTION_POINTER_UP,
            170L,
            200f to 500f,
            400f to 500f,
            600f to 500f,
            index = 2,
        )
        h.frame(MotionEvent.ACTION_POINTER_UP, 180L, 200f to 500f, 400f to 500f, index = 1)
        h.frame(MotionEvent.ACTION_UP, 190L, 200f to 500f)
        assertEquals(1, h.threeFingerCount)
    }

    @Test
    fun sendScrollEmitsHiResAndLegacyTicksAndStickyAsciiReleasesCleanly() {
        val stickyHistory = mutableListOf<Set<Int>>()
        val emitted = mutableListOf<DecodedEvent>()
        var lastZoom = 1.0f
        var lastPanX = 0.0f
        var lastPanY = 0.0f
        val bridge = DisplayInputBridge(
            emit = { raw -> decodePacket(raw, emitted) },
            callbacks = object : DisplayInputBridge.Callbacks {
                override fun onViewportChanged(zoom: Float, panX: Float, panY: Float) {
                    lastZoom = zoom
                    lastPanX = panX
                    lastPanY = panY
                }

                override fun onStickyModifiersChanged(active: Set<Int>) {
                    stickyHistory += active
                }
            },
            clockMs = { 2_000L },
        )

        bridge.sendScroll(deltaVHiRes = -120)
        assertEquals(
            listOf(
                DecodedEvent(
                    LinuxInputCodec.DEV_REL_MOUSE,
                    LinuxInputCodec.EV_REL,
                    LinuxInputCodec.REL_WHEEL_HI_RES,
                    -120,
                ),
                DecodedEvent(
                    LinuxInputCodec.DEV_REL_MOUSE,
                    LinuxInputCodec.EV_REL,
                    LinuxInputCodec.REL_WHEEL,
                    -1,
                ),
            ),
            emitted,
        )

        emitted.clear()
        assertTrue(bridge.toggleStickyModifier(LinuxInputCodec.KEY_LEFTCTRL))
        assertTrue(bridge.hasStickyModifiers)
        bridge.sendAsciiText("c")
        assertFalse(bridge.hasStickyModifiers)
        assertEquals(listOf(setOf(LinuxInputCodec.KEY_LEFTCTRL), emptySet()), stickyHistory)
        assertEquals(
            listOf(
                DecodedEvent(
                    LinuxInputCodec.DEV_KEYBOARD,
                    LinuxInputCodec.EV_KEY,
                    LinuxInputCodec.KEY_LEFTCTRL,
                    1,
                ),
                DecodedEvent(LinuxInputCodec.DEV_KEYBOARD, LinuxInputCodec.EV_KEY, 46, 1),
                DecodedEvent(LinuxInputCodec.DEV_KEYBOARD, LinuxInputCodec.EV_KEY, 46, 0),
                DecodedEvent(
                    LinuxInputCodec.DEV_KEYBOARD,
                    LinuxInputCodec.EV_KEY,
                    LinuxInputCodec.KEY_LEFTCTRL,
                    0,
                ),
            ),
            emitted,
        )

        bridge.setViewportZoom(2.0f)
        assertEquals(2.0f, lastZoom, 1e-4f)
        assertEquals(0.25f, lastPanX, 1e-4f)
        assertEquals(0.25f, lastPanY, 1e-4f)
        bridge.setViewportZoom(1.0f)
        assertEquals(1.0f, lastZoom, 1e-4f)
        assertEquals(0.0f, lastPanX, 1e-4f)
        assertEquals(0.0f, lastPanY, 1e-4f)
    }

    @Test
    fun releaseAllReleasesActiveTouchAndButtonsPerDevice() {
        val h = Harness(DisplayInputBridge.TouchMode.MULTITOUCH)
        h.frame(MotionEvent.ACTION_DOWN, 100L, 400f to 600f)
        h.bridge.setVirtualMouseButton(LinuxInputCodec.BTN_LEFT, true)
        h.emitted.clear()

        h.bridge.releaseAll()
        assertTrue(
            h.emitted.any {
                it.deviceIdx == LinuxInputCodec.DEV_TOUCH &&
                    it.code == LinuxInputCodec.ABS_MT_TRACKING_ID &&
                    it.value == -1
            },
        )
        assertTrue(
            h.emitted.any {
                it.deviceIdx == LinuxInputCodec.DEV_REL_MOUSE &&
                    it.code == LinuxInputCodec.BTN_LEFT &&
                    it.value == 0
            },
        )
    }
}
