package com.github.rosetta.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.HardwareRenderer
import android.graphics.PixelFormat
import android.graphics.RenderEffect
import android.graphics.RenderNode
import android.graphics.Shader
import android.hardware.HardwareBuffer
import android.media.Image
import android.media.ImageReader
import android.os.Build
import android.renderscript.Allocation
import android.renderscript.Element
import android.renderscript.RenderScript
import android.renderscript.ScriptIntrinsicBlur
import androidx.annotation.RequiresApi
import androidx.core.graphics.createBitmap
import androidx.core.graphics.scale
import kotlin.math.roundToInt

/**
 * Applies a Gaussian blur to a [Bitmap] and returns a blurred `ARGB_8888` [Bitmap] with the same
 * dimensions. Uses `HardwareRenderer` + `RenderNode` + `RenderEffect` on Android 12+ (API 31+) and
 * `RenderScript` on Android 8–11 (API 26–30). Safe to call from a background thread.
 */
object BitmapBlur {
    private const val MAX_RENDERSCRIPT_RADIUS = 25f

    /**
     * Returns a blurred copy of [source] with blur [radius] in pixels. When [radius] is `0f`,
     * [source] is returned unchanged. The caller retains ownership of [source].
     */
    fun blur(context: Context, source: Bitmap, radius: Float): Bitmap {
        require(radius >= 0f && radius.isFinite()) {
            "Blur radius must be finite and non-negative: $radius"
        }
        require(source.width > 0 && source.height > 0) {
            "Source bitmap must have positive dimensions: ${source.width}x${source.height}"
        }
        if (radius == 0f) return source
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            blurWithHardwareRenderer(source, radius)
        } else {
            blurWithRenderScript(context, source, radius)
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun blurWithHardwareRenderer(source: Bitmap, radius: Float): Bitmap {
        val width = source.width
        val height = source.height
        val usage = HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE or HardwareBuffer.USAGE_GPU_COLOR_OUTPUT
        val imageReader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 1, usage)
        val renderNode = RenderNode("BitmapBlur").apply {
            setPosition(0, 0, width, height)
            setRenderEffect(RenderEffect.createBlurEffect(radius, radius, Shader.TileMode.CLAMP))
        }
        val renderer = HardwareRenderer().apply {
            isOpaque = !source.hasAlpha()
            setSurface(imageReader.surface)
            setContentRoot(renderNode)
        }
        var image: Image? = null
        var hardwareBuffer: HardwareBuffer? = null
        var hardwareBitmap: Bitmap? = null
        try {
            val canvas = renderNode.beginRecording()
            canvas.drawBitmap(source, 0f, 0f, null)
            renderNode.endRecording()

            val syncResult = renderer.createRenderRequest()
                .setWaitForPresent(true)
                .syncAndDraw()
            val failed = HardwareRenderer.SYNC_LOST_SURFACE_REWARD_IF_FOUND or
                HardwareRenderer.SYNC_CONTEXT_IS_STOPPED or
                HardwareRenderer.SYNC_FRAME_DROPPED
            check((syncResult and failed) == 0) {
                "HardwareRenderer blur failed for ${width}x$height (radius=$radius, sync=$syncResult)"
            }

            image = checkNotNull(imageReader.acquireNextImage()) {
                "ImageReader returned no image for ${width}x$height blur"
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                image.fence.use { it.awaitForever() }
            }
            hardwareBuffer = checkNotNull(image.hardwareBuffer) {
                "Image had no HardwareBuffer for ${width}x$height blur"
            }
            hardwareBitmap = checkNotNull(
                Bitmap.wrapHardwareBuffer(hardwareBuffer, source.colorSpace),
            ) { "Bitmap.wrapHardwareBuffer returned null for ${width}x$height blur" }
            return checkNotNull(hardwareBitmap.copy(Bitmap.Config.ARGB_8888, false)) {
                "Failed to copy blurred ${width}x$height hardware bitmap to ARGB_8888"
            }
        } finally {
            hardwareBitmap?.recycle()
            hardwareBuffer?.close()
            image?.close()
            renderer.destroy()
            renderNode.discardDisplayList()
            imageReader.close()
        }
    }

    // RenderScript is deprecated in API 31 and only reached on API 26–30.
    @Suppress("DEPRECATION")
    private fun blurWithRenderScript(context: Context, source: Bitmap, radius: Float): Bitmap {
        // ScriptIntrinsicBlur caps radius at 25 px; downscale proportionally for larger radii and
        // scale back so the output matches source dimensions.
        val scale = if (radius > MAX_RENDERSCRIPT_RADIUS) MAX_RENDERSCRIPT_RADIUS / radius else 1f
        val working = prepareSoftwareInput(source, scale)
        val blurred = createBitmap(working.width, working.height)
        val renderScript = RenderScript.create(context.applicationContext)
        var input: Allocation? = null
        var output: Allocation? = null
        var script: ScriptIntrinsicBlur? = null
        try {
            input = Allocation.createFromBitmap(renderScript, working)
            output = Allocation.createTyped(renderScript, input.type)
            script = ScriptIntrinsicBlur.create(renderScript, Element.U8_4(renderScript))
            script.setRadius(radius.coerceAtMost(MAX_RENDERSCRIPT_RADIUS))
            script.setInput(input)
            script.forEach(output)
            output.copyTo(blurred)
        } finally {
            script?.destroy()
            output?.destroy()
            input?.destroy()
            renderScript.destroy()
            if (working !== source) working.recycle()
        }
        if (blurred.width == source.width && blurred.height == source.height) return blurred
        return try {
            blurred.scale(source.width, source.height)
        } finally {
            blurred.recycle()
        }
    }

    private fun prepareSoftwareInput(source: Bitmap, scale: Float): Bitmap {
        if (scale < 1f) {
            val width = (source.width * scale).roundToInt().coerceAtLeast(1)
            val height = (source.height * scale).roundToInt().coerceAtLeast(1)
            val scaled = source.scale(width, height)
            if (scaled.config == Bitmap.Config.ARGB_8888) return scaled
            return try {
                checkNotNull(scaled.copy(Bitmap.Config.ARGB_8888, false)) {
                    "Failed to convert scaled ${width}x$height bitmap to ARGB_8888"
                }
            } finally {
                if (scaled !== source) scaled.recycle()
            }
        }
        if (source.config == Bitmap.Config.ARGB_8888) return source
        return checkNotNull(source.copy(Bitmap.Config.ARGB_8888, false)) {
            "Failed to convert ${source.width}x${source.height} bitmap to ARGB_8888"
        }
    }
}
