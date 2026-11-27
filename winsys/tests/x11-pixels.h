#ifndef WINSYS_TEST_X11_PIXELS_H
#define WINSYS_TEST_X11_PIXELS_H

#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

static Window map_window(Display *x, XVisualInfo *v, Colormap colormap,
                         int left, int width, int height) {
    XSetWindowAttributes attrs = {.colormap = colormap, .event_mask = StructureNotifyMask};
    Window window = XCreateWindow(x, RootWindow(x, v->screen), left, 20, width, height, 0,
        v->depth, InputOutput, v->visual, CWColormap | CWEventMask, &attrs);
    XMapWindow(x, window);
    XEvent event;
    do { XWindowEvent(x, window, StructureNotifyMask, &event); } while (event.type != MapNotify);
    return window;
}

static void expect_pixels(Display *x, Window w, XVisualInfo *v, int width, int height,
                          unsigned long top, unsigned long bottom) {
    unsigned long rgb = v->red_mask | v->green_mask | v->blue_mask;
    // Swap submits asynchronously. Sample the visible window after the X server presents it.
    for (int retry = 0; retry < 100; ++retry) {
        XImage *image = XGetImage(x, w, 0, 0, width, height, AllPlanes, ZPixmap);
        if (!image) break;
        unsigned long top_pixel = XGetPixel(image, 8, 8) & rgb;
        unsigned long bottom_pixel = XGetPixel(image, width - 8, height - 8) & rgb;
        XDestroyImage(image);
        if (top_pixel == top && bottom_pixel == bottom) return;
        if (retry == 99)
            fprintf(stderr, "XID %#lx (%dx%d): wanted %#lx/%#lx, saw %#lx/%#lx\n",
                w, width, height, top, bottom, top_pixel, bottom_pixel);
        struct timespec delay = {0, 10000000};
        nanosleep(&delay, NULL);
    }
    exit(EXIT_FAILURE);
}
#endif
