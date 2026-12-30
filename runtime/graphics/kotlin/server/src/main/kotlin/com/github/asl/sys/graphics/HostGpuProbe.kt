package com.github.asl.sys.graphics

import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.GLES20

/**
 * Lightweight host GLES GPU identity probe (`GL_VENDOR` / `GL_RENDERER`).
 *
 * Uses Android's public EGL14/GLES20 APIs on a private 1x1 pbuffer context so `:main` can infer
 * the physical GPU family without ever calling `dlopen("libvulkan.so")` or `vkCreateInstance`,
 * and never calls `eglTerminate(EGL_DEFAULT_DISPLAY)`.
 */
internal object HostGpuProbe {
    data class GpuIdentity(val vendor: String, val renderer: String)

    fun probeGlesIdentity(): GpuIdentity? = runCatching { probeGlesIdentityUnchecked() }.getOrNull()

    private fun probeGlesIdentityUnchecked(): GpuIdentity? {
        val prevDisplay = EGL14.eglGetCurrentDisplay()
        val prevDraw = EGL14.eglGetCurrentSurface(EGL14.EGL_DRAW)
        val prevRead = EGL14.eglGetCurrentSurface(EGL14.EGL_READ)
        val prevContext = EGL14.eglGetCurrentContext()

        val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        if (display == null || display == EGL14.EGL_NO_DISPLAY) return null
        val version = IntArray(2)
        if (!EGL14.eglInitialize(display, version, 0, version, 1)) return null

        val configAttribs = intArrayOf(
            EGL14.EGL_SURFACE_TYPE,
            EGL14.EGL_PBUFFER_BIT,
            EGL14.EGL_RENDERABLE_TYPE,
            EGL14.EGL_OPENGL_ES2_BIT,
            EGL14.EGL_RED_SIZE,
            8,
            EGL14.EGL_GREEN_SIZE,
            8,
            EGL14.EGL_BLUE_SIZE,
            8,
            EGL14.EGL_ALPHA_SIZE,
            8,
            EGL14.EGL_NONE,
        )
        val configs = arrayOfNulls<EGLConfig>(1)
        val numConfigs = IntArray(1)
        if (!EGL14.eglChooseConfig(display, configAttribs, 0, configs, 0, 1, numConfigs, 0) ||
            numConfigs[0] <= 0 ||
            configs[0] == null
        ) {
            return null
        }

        val pbufferAttribs = intArrayOf(
            EGL14.EGL_WIDTH,
            1,
            EGL14.EGL_HEIGHT,
            1,
            EGL14.EGL_NONE,
        )
        val surface = EGL14.eglCreatePbufferSurface(display, configs[0], pbufferAttribs, 0)
        if (surface == null || surface == EGL14.EGL_NO_SURFACE) return null

        val ctxAttribs = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE)
        val context =
            EGL14.eglCreateContext(display, configs[0], EGL14.EGL_NO_CONTEXT, ctxAttribs, 0)
        if (context == null || context == EGL14.EGL_NO_CONTEXT) {
            EGL14.eglDestroySurface(display, surface)
            return null
        }

        return try {
            if (!EGL14.eglMakeCurrent(display, surface, surface, context)) {
                return null
            }
            val vendor = GLES20.glGetString(GLES20.GL_VENDOR)?.trim().orEmpty()
            val renderer = GLES20.glGetString(GLES20.GL_RENDERER)?.trim().orEmpty()
            if (vendor.isEmpty() && renderer.isEmpty()) null else GpuIdentity(vendor, renderer)
        } finally {
            if (prevDisplay != null &&
                prevDisplay != EGL14.EGL_NO_DISPLAY &&
                prevContext != null &&
                prevContext != EGL14.EGL_NO_CONTEXT
            ) {
                EGL14.eglMakeCurrent(
                    prevDisplay,
                    prevDraw ?: EGL14.EGL_NO_SURFACE,
                    prevRead ?: EGL14.EGL_NO_SURFACE,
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
            EGL14.eglDestroyContext(display, context)
            EGL14.eglDestroySurface(display, surface)
        }
    }
}
