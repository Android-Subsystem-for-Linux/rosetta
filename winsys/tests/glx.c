#define GL_GLEXT_PROTOTYPES
#define GLX_GLXEXT_PROTOTYPES
#include <GL/gl.h>
#include <GL/glx.h>
#include <X11/Xlib.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "x11-pixels.h"

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "%s:%d: %s, GL error %#x\n", __FILE__, __LINE__, #expr, glGetError()); exit(EXIT_FAILURE); } } while (0)

static XErrorEvent last_error;

static int record_error(Display *display, XErrorEvent *event) {
    (void)display;
    last_error = *event;
    return 0;
}

int main(void) {
    CHECK(XInitThreads());
    Display *display = XOpenDisplay(NULL);
    CHECK(display);
    int screen = DefaultScreen(display), major, minor;
    CHECK(glXQueryVersion(display, &major, &minor) && major == 1 && minor == 4);
    CHECK(strstr(glXQueryExtensionsString(display, screen), "GLX_ARB_create_context_profile"));
    CHECK(glXGetProcAddress((const GLubyte*)"glClear") == (__GLXextFuncPtr)glClear);
    int visual_spec[] = {GLX_RGBA,GLX_DOUBLEBUFFER,GLX_RED_SIZE,8,GLX_DEPTH_SIZE,16,None};
    XVisualInfo *visual = glXChooseVisual(display,screen,visual_spec);
    CHECK(visual);
    int color_size;
    CHECK(glXGetConfig(display,visual,GLX_BUFFER_SIZE,&color_size)==0 && color_size>=24);
    GLXContext compat = glXCreateContext(display,visual,NULL,True);
    CHECK(compat && glXIsDirect(display,compat));
    Colormap colormap = XCreateColormap(display, RootWindow(display, screen), visual->visual, AllocNone);
    Window window = map_window(display, visual, colormap, 20, 80, 64);
    CHECK(glXMakeCurrent(display,window,compat));
    glClearColor(0,1,0,1);
    glClear(GL_COLOR_BUFFER_BIT);
    unsigned char pix[4];
    glReadPixels(10,10,1,1,GL_RGBA,GL_UNSIGNED_BYTE,pix);
    CHECK(pix[1]==255 && pix[0]==0);
    glXSwapBuffers(display,window);
    glXWaitGL();
    expect_pixels(display, window, visual, 80, 64, visual->green_mask, visual->green_mask);
    unsigned int width=0;
    glXQueryDrawable(display,window,GLX_WIDTH,&width);
    CHECK(width==80);
    int opts[] = {GLX_RENDER_TYPE,GLX_RGBA_BIT,GLX_DRAWABLE_TYPE,GLX_PBUFFER_BIT,GLX_RED_SIZE,8,None};
    int n=0;
    GLXFBConfig *configs=glXChooseFBConfig(display,screen,opts,&n);
    CHECK(configs && n>0);
    const int attrs[]={GLX_CONTEXT_MAJOR_VERSION_ARB,3,GLX_CONTEXT_MINOR_VERSION_ARB,3,
        GLX_CONTEXT_PROFILE_MASK_ARB,GLX_CONTEXT_CORE_PROFILE_BIT_ARB,None};
    PFNGLXCREATECONTEXTATTRIBSARBPROC create=(PFNGLXCREATECONTEXTATTRIBSARBPROC)
        glXGetProcAddressARB((const GLubyte*)"glXCreateContextAttribsARB");
    CHECK(create);
    GLXContext core=create(display,configs[0],compat,True,attrs);
    CHECK(core);
    const int dim[]={GLX_PBUFFER_WIDTH,32,GLX_PBUFFER_HEIGHT,16,None};
    GLXPbuffer pbuf=glXCreatePbuffer(display,configs[0],dim);
    CHECK(pbuf);
    CHECK(glXMakeContextCurrent(display,pbuf,pbuf,core));
    CHECK(glXGetCurrentContext()==core && glXGetCurrentDisplay()==display);
    CHECK(glXGetCurrentReadDrawable()==pbuf && glXGetCurrentDrawable()==pbuf);
    glClearColor(1,0,0,1);
    glClear(GL_COLOR_BUFFER_BIT);
    glReadPixels(0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,pix);
    CHECK(pix[0]==255 && pix[1]==0 && glGetError()==GL_NO_ERROR);
    glXDestroyContext(display,core);
    CHECK(glXGetCurrentContext()==core);
    CHECK(glXMakeCurrent(display,0,NULL));
    CHECK(!glXGetCurrentContext() && !glXGetCurrentDisplay());
    glXDestroyPbuffer(display,pbuf);
    int opcode, event_base, error_base;
    CHECK(XQueryExtension(display, "GLX", &opcode, &event_base, &error_base));
    XErrorHandler saved = XSetErrorHandler(record_error);
    glXDestroyPbuffer(display, pbuf);
    XSync(display, False);
    XSetErrorHandler(saved);
    CHECK(last_error.display == display && last_error.resourceid == pbuf &&
          last_error.request_code == opcode && last_error.error_code >= error_base);
    glXDestroyContext(display,compat);
    XDestroyWindow(display,window);
    XFreeColormap(display,colormap);
    XFree(configs); XFree(visual);
    XCloseDisplay(display);
    return 0;
}
