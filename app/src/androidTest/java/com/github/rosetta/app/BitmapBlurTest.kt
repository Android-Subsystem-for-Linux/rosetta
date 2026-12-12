package com.github.rosetta.app

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorSpace
import android.graphics.Paint
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLExt
import androidx.core.graphics.createBitmap
import androidx.core.graphics.get
import androidx.core.graphics.set
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.app.dashboard.launch.BitmapBlur
import kotlin.math.abs
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class BitmapBlurTest {
    private val context
        get() = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun preservesOrientationAndUniformColor() {
        val quadrants = createBitmap(128, 128)
        Canvas(quadrants).apply {
            val paint = Paint()
            paint.color = Color.RED
            drawRect(0f, 0f, 64f, 64f, paint)
            paint.color = Color.GREEN
            drawRect(64f, 0f, 128f, 64f, paint)
            paint.color = Color.BLUE
            drawRect(0f, 64f, 64f, 128f, paint)
            paint.color = Color.YELLOW
            drawRect(64f, 64f, 128f, 128f, paint)
        }
        try {
            for (radius in listOf(3f, 24f)) {
                val blurred = BitmapBlur.blur(context, quadrants, radius)
                try {
                    assertEquals(128, blurred.width)
                    assertEquals(128, blurred.height)
                    assertEquals(Bitmap.Config.ARGB_8888, blurred.config)
                    // Corners stay in their quadrants without Y-flip or X/Y swap.
                    val topLeft = blurred[4, 4]
                    val topRight = blurred[123, 4]
                    val bottomLeft = blurred[4, 123]
                    val bottomRight = blurred[123, 123]
                    assertTrue("top-left red high: $topLeft", Color.red(topLeft) > 200)
                    assertTrue("top-left green low: $topLeft", Color.green(topLeft) < 50)
                    assertTrue("top-right green high: $topRight", Color.green(topRight) > 200)
                    assertTrue("top-right red low: $topRight", Color.red(topRight) < 50)
                    assertTrue("bottom-left blue high: $bottomLeft", Color.blue(bottomLeft) > 200)
                    assertTrue("bottom-left red low: $bottomLeft", Color.red(bottomLeft) < 50)
                    assertTrue("bottom-right red high: $bottomRight", Color.red(bottomRight) > 200)
                    assertTrue(
                        "bottom-right green high: $bottomRight",
                        Color.green(bottomRight) > 200,
                    )
                    assertTrue("bottom-right blue low: $bottomRight", Color.blue(bottomRight) < 50)
                } finally {
                    blurred.recycle()
                }
            }
        } finally {
            quadrants.recycle()
        }

        // Uniform translucent bitmap checks weight normalization, clamp-to-edge, and premul alpha.
        val uniformColor = Color.argb(160, 128, 64, 192)
        val uniform = createBitmap(96, 96).apply { eraseColor(uniformColor) }
        try {
            val blurred = BitmapBlur.blur(context, uniform, 24f)
            try {
                for ((x, y) in listOf(0 to 0, 95 to 0, 0 to 95, 95 to 95, 48 to 48)) {
                    val actual = blurred[x, y]
                    assertTrue("alpha mismatch at ($x,$y)", abs(Color.alpha(actual) - 160) <= 2)
                    assertTrue("red mismatch at ($x,$y)", abs(Color.red(actual) - 128) <= 3)
                    assertTrue("green mismatch at ($x,$y)", abs(Color.green(actual) - 64) <= 3)
                    assertTrue("blue mismatch at ($x,$y)", abs(Color.blue(actual) - 192) <= 3)
                }
            } finally {
                blurred.recycle()
            }
        } finally {
            uniform.recycle()
        }
    }

    @Test
    fun blursStepEdgeWiderForLargerRadius() {
        val step = createBitmap(256, 64)
        Canvas(step).apply {
            val paint = Paint()
            paint.color = Color.BLACK
            drawRect(0f, 0f, 128f, 64f, paint)
            paint.color = Color.WHITE
            drawRect(128f, 0f, 256f, 64f, paint)
        }
        try {
            val small = BitmapBlur.blur(context, step, 3f)
            val large = BitmapBlur.blur(context, step, 24f)
            try {
                val midSmall = Color.red(small[128, 32])
                val midLarge = Color.red(large[128, 32])
                assertTrue("small midpoint should blend: $midSmall", midSmall in 110..175)
                assertTrue("large midpoint should blend: $midLarge", midLarge in 110..165)

                // 12 px left of the edge is nearly black at radius=3, visibly lit at radius=24.
                val nearEdgeSmall = Color.red(small[116, 32])
                val nearEdgeLarge = Color.red(large[116, 32])
                assertTrue(
                    "radius=24 ($nearEdgeLarge) should spread farther than radius=3 ($nearEdgeSmall)",
                    nearEdgeLarge > nearEdgeSmall + 30,
                )

                // Transition across the horizontal edge stays non-decreasing.
                var prev = 0
                for (x in 0 until 256 step 4) {
                    val current = Color.red(large[x, 32])
                    assertTrue("non-monotonic at x=$x: $current < $prev", current >= prev - 1)
                    prev = current
                }
            } finally {
                small.recycle()
                large.recycle()
            }
        } finally {
            step.recycle()
        }
    }

    @Test
    fun handlesEdgeDimensionsAndFormats() {
        val tiny = createBitmap(1, 1).apply { this[0, 0] = Color.MAGENTA }
        try {
            assertSame(tiny, BitmapBlur.blur(context, tiny, 0f))
            val blurredTiny = BitmapBlur.blur(context, tiny, 16f)
            try {
                assertEquals(Color.MAGENTA, blurredTiny[0, 0])
            } finally {
                blurredTiny.recycle()
            }
        } finally {
            tiny.recycle()
        }

        // Narrow 64x1, odd 127x93, RGB_565 opaque, Display P3, and phone-sized 1080x2400.
        val narrow = createBitmap(64, 1).apply { eraseColor(Color.CYAN) }
        val odd = createBitmap(127, 93).apply { eraseColor(Color.LTGRAY) }
        val rgb565 = createBitmap(80, 60, Bitmap.Config.RGB_565).apply { eraseColor(Color.BLUE) }
        val displayP3 = ColorSpace.get(ColorSpace.Named.DISPLAY_P3)
        val wideGamut = createBitmap(64, 64, Bitmap.Config.ARGB_8888, false, displayP3)
            .apply { eraseColor(Color.GREEN) }
        val fullScreen = createBitmap(1080, 2400).apply { eraseColor(Color.DKGRAY) }
        try {
            BitmapBlur.blur(context, narrow, 40f).let {
                try {
                    assertEquals(64, it.width)
                    assertEquals(1, it.height)
                    assertEquals(Color.CYAN, it[32, 0])
                } finally {
                    it.recycle()
                }
            }
            BitmapBlur.blur(context, odd, 40f).let {
                try {
                    assertEquals(127, it.width)
                    assertEquals(93, it.height)
                } finally {
                    it.recycle()
                }
            }
            BitmapBlur.blur(context, rgb565, 10f).let {
                try {
                    assertEquals(Bitmap.Config.ARGB_8888, it.config)
                    assertFalse(it.hasAlpha())
                    assertEquals(Color.BLUE, it[40, 30])
                } finally {
                    it.recycle()
                }
            }
            BitmapBlur.blur(context, wideGamut, 10f).let {
                try {
                    assertEquals(displayP3, it.colorSpace)
                    assertFalse(it.hasAlpha())
                } finally {
                    it.recycle()
                }
            }
            BitmapBlur.blur(context, fullScreen, 24f).let {
                try {
                    assertEquals(1080, it.width)
                    assertEquals(2400, it.height)
                    assertEquals(Color.DKGRAY, it[540, 1200])
                } finally {
                    it.recycle()
                }
            }
        } finally {
            narrow.recycle()
            odd.recycle()
            rgb565.recycle()
            wideGamut.recycle()
            fullScreen.recycle()
        }
    }

    @Test
    fun restoresCallerEglContext() {
        val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        val version = IntArray(2)
        assertTrue(EGL14.eglInitialize(display, version, 0, version, 1))
        val configs = arrayOfNulls<EGLConfig>(1)
        val numConfigs = IntArray(1)
        val configAttribs = intArrayOf(
            EGL14.EGL_RENDERABLE_TYPE,
            EGLExt.EGL_OPENGL_ES3_BIT_KHR,
            EGL14.EGL_SURFACE_TYPE,
            EGL14.EGL_PBUFFER_BIT,
            EGL14.EGL_NONE,
        )
        assertTrue(EGL14.eglChooseConfig(display, configAttribs, 0, configs, 0, 1, numConfigs, 0))
        val surface = EGL14.eglCreatePbufferSurface(
            display,
            configs[0],
            intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE),
            0,
        )
        val eglContext = EGL14.eglCreateContext(
            display,
            configs[0],
            EGL14.EGL_NO_CONTEXT,
            intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE),
            0,
        )
        val sample = createBitmap(32, 32).apply { eraseColor(Color.WHITE) }
        try {
            assertTrue(EGL14.eglMakeCurrent(display, surface, surface, eglContext))
            val blurred = BitmapBlur.blur(context, sample, 8f)
            blurred.recycle()
            assertEquals(eglContext, EGL14.eglGetCurrentContext())
            assertEquals(surface, EGL14.eglGetCurrentSurface(EGL14.EGL_DRAW))
        } finally {
            sample.recycle()
            EGL14.eglMakeCurrent(
                display,
                EGL14.EGL_NO_SURFACE,
                EGL14.EGL_NO_SURFACE,
                EGL14.EGL_NO_CONTEXT,
            )
            EGL14.eglDestroySurface(display, surface)
            EGL14.eglDestroyContext(display, eglContext)
            EGL14.eglTerminate(display)
            EGL14.eglReleaseThread()
        }
    }
}
