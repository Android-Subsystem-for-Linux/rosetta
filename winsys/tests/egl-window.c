#define _GNU_SOURCE
#include <dlfcn.h>
#include <EGL/egl.h>
#include <EGL/eglext.h>
#ifdef WINSYS_TEST_GLES
#include <GLES3/gl3.h>
#else
#include <GL/gl.h>
#endif
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "x11-pixels.h"

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "%s:%d: %s (EGL %#x)\n", __FILE__, __LINE__, #expr, eglGetError()); exit(1); } } while (0)

static void draw(EGLDisplay d, EGLSurface surface, int width, int height, int blue) {
    glDisable(GL_SCISSOR_TEST);
    glClearColor(0, 1, 0, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_SCISSOR_TEST);
    glScissor(0, 0, width, height / 2);
    glClearColor(!blue, 0, blue, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    CHECK(eglSwapBuffers(d, surface));
}

struct bound_window {
    EGLDisplay display;
    EGLSurface surface;
    EGLContext context;
};

static void *retire_on_exit(void *arg) {
    struct bound_window *w = arg;
    CHECK(eglMakeCurrent(w->display, w->surface, w->surface, w->context));
    CHECK(eglDestroySurface(w->display, w->surface));
    CHECK(eglDestroyContext(w->display, w->context));
    // Thread exit releases the final binding to the retired objects.
    return NULL;
}

int main(void) {
    CHECK(XInitThreads());
    Display *x = XOpenDisplay(NULL);
    CHECK(x);
    const EGLAttrib native_screen[] = {EGL_PLATFORM_X11_SCREEN_KHR, DefaultScreen(x), EGL_NONE};
    EGLDisplay d = eglGetPlatformDisplay(EGL_PLATFORM_X11_KHR, x, native_screen);
    CHECK(d && eglInitialize(d, NULL, NULL));
    const EGLint screen[] = {EGL_PLATFORM_X11_SCREEN_EXT, DefaultScreen(x), EGL_NONE};
    PFNEGLGETPLATFORMDISPLAYEXTPROC get_display = (PFNEGLGETPLATFORMDISPLAYEXTPROC)
        eglGetProcAddress("eglGetPlatformDisplayEXT");
    CHECK(get_display && get_display(EGL_PLATFORM_X11_EXT, x, screen) == d);
#ifdef WINSYS_TEST_GLES
    CHECK(eglBindAPI(EGL_OPENGL_ES_API));
    const EGLint api_bit = EGL_OPENGL_ES3_BIT;
    const EGLint context_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
#else
    CHECK(eglBindAPI(EGL_OPENGL_API));
    const EGLint api_bit = EGL_OPENGL_BIT;
    const EGLint context_attrs[] = {EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 3,
        EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT, EGL_NONE};
#endif
    const EGLint attrs[] = {EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, api_bit,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_NONE};
    EGLConfig config;
    EGLint count, id;
    CHECK(eglChooseConfig(d, attrs, &config, 1, &count) && count == 1);
    CHECK(eglGetConfigAttrib(d, config, EGL_NATIVE_VISUAL_ID, &id) && id);
    XVisualInfo search = {.visualid = (VisualID)id};
    XVisualInfo *v = XGetVisualInfo(x, VisualIDMask, &search, &count);
    CHECK(v && count);
    Colormap colormap = XCreateColormap(x, RootWindow(x, v->screen), v->visual, AllocNone);
    Window windows[] = {map_window(x, v, colormap, 20, 80, 48), map_window(x, v, colormap, 200, 80, 48)};
    EGLSurface surfaces[] = {eglCreatePlatformWindowSurface(d, config, &windows[0], NULL),
                             eglCreateWindowSurface(d, config, windows[1], NULL)};
    EGLContext ctx = eglCreateContext(d, config, EGL_NO_CONTEXT, context_attrs);
    CHECK(ctx && surfaces[0] && surfaces[1]);
    Display *second_x = XOpenDisplay(NULL);
    CHECK(second_x);
    EGLDisplay second = eglGetPlatformDisplay(EGL_PLATFORM_X11_KHR, second_x, NULL);
    CHECK(second && eglInitialize(second, NULL, NULL));
    if (second != d) {
        CHECK(!eglMakeCurrent(second, surfaces[0], surfaces[0], ctx));
        CHECK(eglGetError() != EGL_SUCCESS);
        CHECK(!eglDestroySurface(second, surfaces[0]));
        CHECK(eglGetError() == EGL_BAD_SURFACE);
        CHECK(!eglDestroyContext(second, ctx));
        CHECK(eglGetError() == EGL_BAD_CONTEXT);
        CHECK(eglTerminate(second));
    }
    XCloseDisplay(second_x);
    for (int frame = 0; frame < 12; ++frame) {
        int which = frame % 2, blue = (frame / 2 + which) % 2;
        XRaiseWindow(x, windows[which]);
        XSync(x, False);
        CHECK(eglMakeCurrent(d, surfaces[which], surfaces[which], ctx));
        CHECK(eglGetCurrentDisplay() == d && eglGetCurrentSurface(EGL_DRAW) == surfaces[which]);
        if (frame == 0) {
            const char *version = (const char *)glGetString(GL_VERSION);
            Dl_info origin = {0};
            CHECK(version && dladdr((void *)glClear, &origin));
            char *provider = realpath(origin.dli_fname, NULL);
            CHECK(provider);
#ifdef WINSYS_TEST_GLES
            CHECK(strncmp(version, "OpenGL ES ", 10) == 0);
#else
            CHECK(strstr(provider, "/libmobileglues.so"));
#endif
            printf("GL_VERSION=%s, GL_RENDERER=%s, glClear=%s\n",
                version, glGetString(GL_RENDERER), provider);
            free(provider);
        }
        draw(d, surfaces[which], 80, 48, blue);
        expect_pixels(x, windows[which], v, 80, 48, v->green_mask, blue ? v->blue_mask : v->red_mask);
    }
    XSelectInput(x, windows[1], StructureNotifyMask | ExposureMask);
    XResizeWindow(x, windows[1], 96, 64);
    XEvent event;
    do { XWindowEvent(x, windows[1], StructureNotifyMask, &event); }
    while (event.type != ConfigureNotify || event.xconfigure.width != 96 || event.xconfigure.height != 64);
    XSync(x, False);
    while (XCheckTypedWindowEvent(x, windows[1], Expose, &event)) {}
    draw(d, surfaces[1], 96, 64, 0);
    XWindowEvent(x, windows[1], ExposureMask, &event);
    CHECK(event.type == Expose && event.xexpose.width == 96 && event.xexpose.height == 64);
    draw(d, surfaces[1], 96, 64, 1);
    expect_pixels(x, windows[1], v, 96, 64, v->green_mask, v->blue_mask);
    CHECK(eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    CHECK(eglDestroySurface(d, surfaces[0]));
    struct bound_window retired = {d, surfaces[1], ctx};
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, retire_on_exit, &retired) == 0);
    CHECK(pthread_join(thread, NULL) == 0);
    EGLSurface replacement = eglCreatePlatformWindowSurface(d, config, &windows[1], NULL);
    ctx = eglCreateContext(d, config, EGL_NO_CONTEXT, context_attrs);
    CHECK(replacement && ctx && eglMakeCurrent(d, replacement, replacement, ctx));
    draw(d, replacement, 96, 64, 0);
    expect_pixels(x, windows[1], v, 96, 64, v->green_mask, v->red_mask);
    CHECK(eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    CHECK(eglDestroySurface(d, replacement) && eglDestroyContext(d, ctx) && eglTerminate(d));
    XDestroyWindow(x, windows[0]);
    XDestroyWindow(x, windows[1]);
    XFreeColormap(x, colormap);
    XFree(v);
    XCloseDisplay(x);
}
