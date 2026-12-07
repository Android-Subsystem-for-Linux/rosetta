package com.github.rosetta.app

import android.content.Context
import android.content.res.AssetManager
import android.graphics.Bitmap
import android.graphics.ColorSpace
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLExt
import android.opengl.EGLSurface
import android.opengl.GLES30
import android.opengl.GLUtils
import androidx.core.graphics.createBitmap
import java.nio.ByteBuffer
import kotlin.math.ceil
import kotlin.math.exp

/**
 * Applies a Gaussian blur to a [Bitmap] using OpenGL ES 3.0 and returns a blurred `ARGB_8888`
 * [Bitmap] with the same dimensions. Uses a single code path on Android 10.0+ (API 29+) and is safe
 * to call from any thread.
 */
object BitmapBlur {
    // Matches Android HWUI Blur::convertRadiusToSigma (1 / sqrt(3) * radius + 0.5).
    private const val BLUR_SIGMA_SCALE = 0.57735f
    private const val MAX_SIGMA = 4.0f
    private const val MAX_SIDE_TAPS = 7
    private const val VERTEX_SHADER_ASSET = "shaders/bitmap_blur.vert"
    private const val FRAGMENT_SHADER_ASSET = "shaders/bitmap_blur.frag"

    private val COLOR_ATTACHMENT_ZERO = intArrayOf(GLES30.GL_COLOR_ATTACHMENT0)
    private val COPY_KERNEL = Kernel(1f, 0, FloatArray(0), FloatArray(0))

    @Volatile
    private var shaderSources: ShaderSources? = null

    /**
     * Returns a blurred copy of [source] with blur [radius] in pixels. When [radius] is `0f`,
     * [source] is returned unchanged. The caller retains ownership of [source].
     */
    fun blur(context: Context, source: Bitmap, radius: Float): Bitmap {
        require(radius >= 0f && radius.isFinite()) {
            "Blur radius must be finite and non-negative: $radius"
        }
        require(!source.isRecycled) { "Source bitmap is recycled" }
        require(source.width > 0 && source.height > 0) {
            "Source bitmap must have positive dimensions: ${source.width}x${source.height}"
        }
        if (radius == 0f) return source

        val sources = loadShaders(context.applicationContext.assets)
        val upload = prepareUploadBitmap(source)
        return try {
            val sigma = BLUR_SIGMA_SCALE * radius + 0.5f
            GlSession().use { it.blur(upload, sigma, sources) }
        } finally {
            if (upload !== source) upload.recycle()
        }
    }

    private fun loadShaders(assets: AssetManager): ShaderSources {
        shaderSources?.let { return it }
        return synchronized(this) {
            shaderSources ?: ShaderSources(
                vertex = readAsset(assets, VERTEX_SHADER_ASSET),
                fragment = readAsset(assets, FRAGMENT_SHADER_ASSET),
            ).also { shaderSources = it }
        }
    }

    private fun readAsset(assets: AssetManager, path: String): String =
        assets.open(path).bufferedReader().use { it.readText() }

    private fun prepareUploadBitmap(source: Bitmap): Bitmap {
        if (source.config == Bitmap.Config.ARGB_8888) return source
        return checkNotNull(source.copy(Bitmap.Config.ARGB_8888, false)) {
            "Failed to convert ${source.width}x${source.height} bitmap (${source.config}) to ARGB_8888"
        }
    }

    private fun shouldDownsample(current: Int, original: Int, sigma: Float): Boolean =
        current > 1 && sigma / (original.toFloat() / current) > MAX_SIGMA

    private fun buildKernel(sigma: Float): Kernel {
        val halfWidth = ceil(3.0 * sigma).toInt().coerceAtLeast(1)
        val twoSigmaSq = 2.0 * sigma * sigma
        val raw = DoubleArray(halfWidth + 1)
        raw[0] = 1.0
        var total = 1.0
        for (i in 1..halfWidth) {
            val weight = exp(-(i * i) / twoSigmaSq)
            raw[i] = weight
            total += 2.0 * weight
        }

        val sideCount = (halfWidth + 1) / 2
        check(sideCount <= MAX_SIDE_TAPS) {
            "Gaussian kernel side taps ($sideCount) exceed shader limit ($MAX_SIDE_TAPS) for sigma=$sigma"
        }
        val offsets = FloatArray(sideCount)
        val weights = FloatArray(sideCount)
        var tap = 0
        var i = 1
        while (i <= halfWidth) {
            val w1 = raw[i] / total
            if (i + 1 <= halfWidth) {
                val w2 = raw[i + 1] / total
                val combined = w1 + w2
                offsets[tap] = (i + w2 / combined).toFloat()
                weights[tap] = combined.toFloat()
                i += 2
            } else {
                offsets[tap] = i.toFloat()
                weights[tap] = w1.toFloat()
                i += 1
            }
            tap += 1
        }
        return Kernel((raw[0] / total).toFloat(), sideCount, offsets, weights)
    }

    private class ShaderSources(val vertex: String, val fragment: String)

    private class Kernel(
        val centerWeight: Float,
        val sideTapCount: Int,
        val offsets: FloatArray,
        val weights: FloatArray,
    )

    private class Program(
        val id: Int,
        val texture: Int,
        val texelStep: Int,
        val sideTapCount: Int,
        val centerWeight: Int,
        val offsets: Int,
        val weights: Int,
    )

    private class GlSession : AutoCloseable {
        private val prevDisplay = EGL14.eglGetCurrentDisplay()
        private val prevDrawSurface = EGL14.eglGetCurrentSurface(EGL14.EGL_DRAW)
        private val prevReadSurface = EGL14.eglGetCurrentSurface(EGL14.EGL_READ)
        private val prevContext = EGL14.eglGetCurrentContext()

        private var display: EGLDisplay = EGL14.EGL_NO_DISPLAY
        private var initialized = false
        private var surface: EGLSurface = EGL14.EGL_NO_SURFACE
        private var context: EGLContext = EGL14.EGL_NO_CONTEXT
        private var closed = false

        init {
            try {
                display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
                check(display != EGL14.EGL_NO_DISPLAY) { "eglGetDisplay failed: ${eglError()}" }

                val version = IntArray(2)
                check(EGL14.eglInitialize(display, version, 0, version, 1)) {
                    "eglInitialize failed: ${eglError()}"
                }
                initialized = true

                val config = chooseConfig(display)
                val surfaceAttribs = intArrayOf(
                    EGL14.EGL_WIDTH,
                    1,
                    EGL14.EGL_HEIGHT,
                    1,
                    EGL14.EGL_NONE,
                )
                surface = EGL14.eglCreatePbufferSurface(display, config, surfaceAttribs, 0)
                check(surface != EGL14.EGL_NO_SURFACE) {
                    "eglCreatePbufferSurface failed: ${eglError()}"
                }

                val contextAttribs = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE)
                context = EGL14.eglCreateContext(
                    display,
                    config,
                    EGL14.EGL_NO_CONTEXT,
                    contextAttribs,
                    0,
                )
                check(context != EGL14.EGL_NO_CONTEXT) {
                    "eglCreateContext(GLES 3.0) failed: ${eglError()}"
                }
                check(EGL14.eglMakeCurrent(display, surface, surface, context)) {
                    "eglMakeCurrent failed: ${eglError()}"
                }
            } catch (error: Throwable) {
                close()
                throw error
            }
        }

        fun blur(upload: Bitmap, sigma: Float, sources: ShaderSources): Bitmap {
            val width = upload.width
            val height = upload.height
            val maxTextureSize = queryInt(GLES30.GL_MAX_TEXTURE_SIZE)
            check(width <= maxTextureSize && height <= maxTextureSize) {
                "Source bitmap ${width}x$height exceeds GL_MAX_TEXTURE_SIZE ($maxTextureSize)"
            }

            val textures = mutableListOf<Int>()
            var programId = 0
            var fbo = 0
            var vao = 0
            try {
                GLES30.glDisable(GLES30.GL_DITHER)
                val program = createProgram(sources)
                programId = program.id
                GLES30.glUseProgram(program.id)
                GLES30.glUniform1i(program.texture, 0)

                fbo = genId(GLES30::glGenFramebuffers, "glGenFramebuffers")
                vao = genId(GLES30::glGenVertexArrays, "glGenVertexArrays")
                GLES30.glBindFramebuffer(GLES30.GL_FRAMEBUFFER, fbo)
                GLES30.glBindVertexArray(vao)
                GLES30.glActiveTexture(GLES30.GL_TEXTURE0)

                val fullTex = createTexture(width, height, textures)
                GLES30.glPixelStorei(GLES30.GL_UNPACK_ALIGNMENT, 4)
                GLUtils.texSubImage2D(
                    GLES30.GL_TEXTURE_2D,
                    0,
                    0,
                    0,
                    upload,
                    GLES30.GL_RGBA,
                    GLES30.GL_UNSIGNED_BYTE,
                )
                checkGlError("texSubImage2D(${width}x$height)")

                val outputTex = runBlurPipeline(program, fullTex, width, height, sigma, textures)
                return readPixels(outputTex, upload)
            } finally {
                GLES30.glBindFramebuffer(GLES30.GL_FRAMEBUFFER, 0)
                GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, 0)
                GLES30.glBindVertexArray(0)
                GLES30.glUseProgram(0)
                if (textures.isNotEmpty()) {
                    val ids = textures.toIntArray()
                    GLES30.glDeleteTextures(ids.size, ids, 0)
                }
                if (vao != 0) GLES30.glDeleteVertexArrays(1, intArrayOf(vao), 0)
                if (fbo != 0) GLES30.glDeleteFramebuffers(1, intArrayOf(fbo), 0)
                if (programId != 0) GLES30.glDeleteProgram(programId)
            }
        }

        private fun runBlurPipeline(
            program: Program,
            fullTex: Int,
            width: Int,
            height: Int,
            sigma: Float,
            textures: MutableList<Int>,
        ): Int {
            var currentTex = fullTex
            var workW = width
            var workH = height

            // Progressive 2x downsampling prevents aliasing when reducing large blur radii.
            while (shouldDownsample(workW, width, sigma) ||
                shouldDownsample(workH, height, sigma)
            ) {
                val nextW = if (shouldDownsample(workW, width, sigma)) (workW + 1) / 2 else workW
                val nextH = if (shouldDownsample(workH, height, sigma)) (workH + 1) / 2 else workH
                val nextTex = createTexture(nextW, nextH, textures)
                renderPass(program, currentTex, nextTex, nextW, nextH, COPY_KERNEL, 0f, 0f)
                if (currentTex != fullTex) {
                    deleteTexture(currentTex, textures)
                }
                currentTex = nextTex
                workW = nextW
                workH = nextH
            }

            if (workW > 1 || workH > 1) {
                var scratchTex = createTexture(workW, workH, textures)
                if (workW > 1) {
                    val kernelX = buildKernel(sigma / (width.toFloat() / workW))
                    renderPass(
                        program,
                        currentTex,
                        scratchTex,
                        workW,
                        workH,
                        kernelX,
                        1f / workW,
                        0f,
                    )
                    val previous = currentTex
                    currentTex = scratchTex
                    scratchTex = previous
                }
                if (workH > 1) {
                    val kernelY = buildKernel(sigma / (height.toFloat() / workH))
                    renderPass(
                        program,
                        currentTex,
                        scratchTex,
                        workW,
                        workH,
                        kernelY,
                        0f,
                        1f / workH,
                    )
                    currentTex = scratchTex
                }
            }

            if (workW == width && workH == height) return currentTex
            renderPass(program, currentTex, fullTex, width, height, COPY_KERNEL, 0f, 0f)
            return fullTex
        }

        private fun renderPass(
            program: Program,
            srcTex: Int,
            dstTex: Int,
            dstWidth: Int,
            dstHeight: Int,
            kernel: Kernel,
            stepX: Float,
            stepY: Float,
        ) {
            GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, srcTex)
            GLES30.glFramebufferTexture2D(
                GLES30.GL_FRAMEBUFFER,
                GLES30.GL_COLOR_ATTACHMENT0,
                GLES30.GL_TEXTURE_2D,
                dstTex,
                0,
            )
            checkFramebuffer(dstWidth, dstHeight)
            GLES30.glInvalidateFramebuffer(GLES30.GL_FRAMEBUFFER, 1, COLOR_ATTACHMENT_ZERO, 0)
            GLES30.glViewport(0, 0, dstWidth, dstHeight)
            GLES30.glUniform2f(program.texelStep, stepX, stepY)
            GLES30.glUniform1i(program.sideTapCount, kernel.sideTapCount)
            GLES30.glUniform1f(program.centerWeight, kernel.centerWeight)
            if (kernel.sideTapCount > 0) {
                GLES30.glUniform1fv(program.offsets, kernel.sideTapCount, kernel.offsets, 0)
                GLES30.glUniform1fv(program.weights, kernel.sideTapCount, kernel.weights, 0)
            }
            GLES30.glDrawArrays(GLES30.GL_TRIANGLES, 0, 3)
            checkGlError("glDrawArrays(${dstWidth}x$dstHeight)")
        }

        private fun readPixels(outputTex: Int, template: Bitmap): Bitmap {
            val width = template.width
            val height = template.height
            GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, 0)
            GLES30.glFramebufferTexture2D(
                GLES30.GL_FRAMEBUFFER,
                GLES30.GL_COLOR_ATTACHMENT0,
                GLES30.GL_TEXTURE_2D,
                outputTex,
                0,
            )
            checkFramebuffer(width, height)

            val pixels = ByteBuffer.allocateDirect(width * height * 4)
            GLES30.glPixelStorei(GLES30.GL_PACK_ALIGNMENT, 4)
            GLES30.glReadPixels(
                0,
                0,
                width,
                height,
                GLES30.GL_RGBA,
                GLES30.GL_UNSIGNED_BYTE,
                pixels,
            )
            checkGlError("glReadPixels(${width}x$height)")
            pixels.rewind()

            val colorSpace = template.colorSpace ?: ColorSpace.get(ColorSpace.Named.SRGB)
            val output = createBitmap(
                width,
                height,
                Bitmap.Config.ARGB_8888,
                template.hasAlpha(),
                colorSpace,
            )
            output.copyPixelsFromBuffer(pixels)
            return output
        }

        private fun createProgram(sources: ShaderSources): Program {
            var vertexShader = 0
            var fragmentShader = 0
            var programId = 0
            try {
                vertexShader = compileShader(GLES30.GL_VERTEX_SHADER, sources.vertex)
                fragmentShader = compileShader(GLES30.GL_FRAGMENT_SHADER, sources.fragment)
                programId = GLES30.glCreateProgram()
                check(programId != 0) { "glCreateProgram failed: ${glError()}" }
                GLES30.glAttachShader(programId, vertexShader)
                GLES30.glAttachShader(programId, fragmentShader)
                GLES30.glLinkProgram(programId)
                val status = IntArray(1)
                GLES30.glGetProgramiv(programId, GLES30.GL_LINK_STATUS, status, 0)
                check(status[0] == GLES30.GL_TRUE) {
                    "glLinkProgram failed: ${GLES30.glGetProgramInfoLog(programId)}"
                }
                return Program(
                    id = programId,
                    texture = requireUniform(programId, "uTexture"),
                    texelStep = requireUniform(programId, "uTexelStep"),
                    sideTapCount = requireUniform(programId, "uSideTapCount"),
                    centerWeight = requireUniform(programId, "uCenterWeight"),
                    offsets = requireUniform(programId, "uOffsets"),
                    weights = requireUniform(programId, "uWeights"),
                ).also { programId = 0 }
            } finally {
                if (vertexShader != 0) GLES30.glDeleteShader(vertexShader)
                if (fragmentShader != 0) GLES30.glDeleteShader(fragmentShader)
                if (programId != 0) GLES30.glDeleteProgram(programId)
            }
        }

        private fun compileShader(type: Int, source: String): Int {
            val shader = GLES30.glCreateShader(type)
            check(shader != 0) {
                "glCreateShader(type=0x${type.toString(16)}) failed: ${glError()}"
            }
            GLES30.glShaderSource(shader, source)
            GLES30.glCompileShader(shader)
            val status = IntArray(1)
            GLES30.glGetShaderiv(shader, GLES30.GL_COMPILE_STATUS, status, 0)
            if (status[0] != GLES30.GL_TRUE) {
                val log = GLES30.glGetShaderInfoLog(shader)
                GLES30.glDeleteShader(shader)
                error("glCompileShader(type=0x${type.toString(16)}) failed: $log")
            }
            return shader
        }

        private fun requireUniform(program: Int, name: String): Int {
            val location = GLES30.glGetUniformLocation(program, name)
            check(location >= 0) { "Uniform '$name' not found in GLES 3.0 blur program" }
            return location
        }

        private fun createTexture(width: Int, height: Int, tracked: MutableList<Int>): Int {
            val texture = genId(GLES30::glGenTextures, "glGenTextures")
            tracked.add(texture)
            GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, texture)
            val target = GLES30.GL_TEXTURE_2D
            GLES30.glTexParameteri(target, GLES30.GL_TEXTURE_MIN_FILTER, GLES30.GL_LINEAR)
            GLES30.glTexParameteri(target, GLES30.GL_TEXTURE_MAG_FILTER, GLES30.GL_LINEAR)
            GLES30.glTexParameteri(target, GLES30.GL_TEXTURE_WRAP_S, GLES30.GL_CLAMP_TO_EDGE)
            GLES30.glTexParameteri(target, GLES30.GL_TEXTURE_WRAP_T, GLES30.GL_CLAMP_TO_EDGE)
            GLES30.glTexStorage2D(target, 1, GLES30.GL_RGBA8, width, height)
            checkGlError("glTexStorage2D(${width}x$height)")
            return texture
        }

        private fun deleteTexture(texture: Int, tracked: MutableList<Int>) {
            tracked.remove(texture)
            GLES30.glDeleteTextures(1, intArrayOf(texture), 0)
        }

        private fun checkFramebuffer(width: Int, height: Int) {
            val status = GLES30.glCheckFramebufferStatus(GLES30.GL_FRAMEBUFFER)
            check(status == GLES30.GL_FRAMEBUFFER_COMPLETE) {
                "Incomplete framebuffer for ${width}x$height: 0x${status.toString(16)}"
            }
        }

        private fun chooseConfig(display: EGLDisplay): EGLConfig {
            val attribs = intArrayOf(
                EGL14.EGL_RED_SIZE,
                8,
                EGL14.EGL_GREEN_SIZE,
                8,
                EGL14.EGL_BLUE_SIZE,
                8,
                EGL14.EGL_ALPHA_SIZE,
                8,
                EGL14.EGL_RENDERABLE_TYPE,
                EGLExt.EGL_OPENGL_ES3_BIT_KHR,
                EGL14.EGL_SURFACE_TYPE,
                EGL14.EGL_PBUFFER_BIT,
                EGL14.EGL_NONE,
            )
            val configs = arrayOfNulls<EGLConfig>(1)
            val count = IntArray(1)
            check(
                EGL14.eglChooseConfig(display, attribs, 0, configs, 0, 1, count, 0) &&
                    count[0] > 0 &&
                    configs[0] != null,
            ) { "No GLES 3.0 RGBA8 Pbuffer EGLConfig found: ${eglError()}" }
            return checkNotNull(configs[0])
        }

        private fun queryInt(pname: Int): Int {
            val value = IntArray(1)
            GLES30.glGetIntegerv(pname, value, 0)
            checkGlError("glGetIntegerv(0x${pname.toString(16)})")
            return value[0]
        }

        private fun genId(generator: (Int, IntArray, Int) -> Unit, name: String): Int {
            val ids = IntArray(1)
            generator(1, ids, 0)
            check(ids[0] != 0) { "$name failed: ${glError()}" }
            return ids[0]
        }

        private fun checkGlError(operation: String) {
            val error = GLES30.glGetError()
            check(error == GLES30.GL_NO_ERROR) {
                "$operation failed: 0x${error.toString(16)}"
            }
        }

        private fun glError(): String = "0x${GLES30.glGetError().toString(16)}"

        private fun eglError(): String = GLUtils.getEGLErrorString(EGL14.eglGetError())

        override fun close() {
            if (closed) return
            closed = true
            val hadPrevious =
                prevDisplay != EGL14.EGL_NO_DISPLAY && prevContext != EGL14.EGL_NO_CONTEXT
            if (initialized) {
                if (hadPrevious) {
                    EGL14.eglMakeCurrent(
                        prevDisplay,
                        prevDrawSurface,
                        prevReadSurface,
                        prevContext,
                    )
                } else {
                    EGL14.eglMakeCurrent(
                        display,
                        EGL14.EGL_NO_SURFACE,
                        EGL14.EGL_NO_SURFACE,
                        EGL14.EGL_NO_CONTEXT,
                    )
                }
            }
            if (surface != EGL14.EGL_NO_SURFACE) {
                EGL14.eglDestroySurface(display, surface)
                surface = EGL14.EGL_NO_SURFACE
            }
            if (context != EGL14.EGL_NO_CONTEXT) {
                EGL14.eglDestroyContext(display, context)
                context = EGL14.EGL_NO_CONTEXT
            }
            if (initialized) {
                EGL14.eglTerminate(display)
                initialized = false
            }
            if (!hadPrevious) {
                EGL14.eglReleaseThread()
            }
        }
    }
}
