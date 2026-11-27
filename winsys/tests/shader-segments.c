#define GL_GLEXT_PROTOTYPES
#include <EGL/egl.h>
#include <GL/gl.h>
#include <GL/glext.h>
#include <stdio.h>
#include <stdlib.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #expr); exit(EXIT_FAILURE); } } while (0)

static GLuint compile(GLenum stage, GLsizei count, const GLchar *const *source, const GLint *lengths) {
    GLuint shader = glCreateShader(stage);
    glShaderSource(shader, count, source, lengths);
    glCompileShader(shader);
    GLint ok;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[1024];
        glGetShaderInfoLog(shader, sizeof(log), NULL, log);
        fprintf(stderr, "shader %#x: %s\n", stage, log);
        exit(EXIT_FAILURE);
    }
    return shader;
}

int main(void) {
    EGLDisplay display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    CHECK(display && eglInitialize(display, NULL, NULL) && eglBindAPI(EGL_OPENGL_API));
    const EGLint attrs[] = {EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE};
    EGLConfig config;
    EGLint found;
    CHECK(eglChooseConfig(display, attrs, &config, 1, &found) && found == 1);
    const EGLint size[] = {EGL_WIDTH, 16, EGL_HEIGHT, 16, EGL_NONE};
    const EGLint profile[] = {EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 3,
        EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT, EGL_NONE};
    EGLSurface surface = eglCreatePbufferSurface(display, config, size);
    EGLContext context = eglCreateContext(display, config, EGL_NO_CONTEXT, profile);
    CHECK(surface && context && eglMakeCurrent(display, surface, surface, context));

    const GLchar *vertex[] = {
        "#version 330 core\nconst vec2 positions[3] = vec2[3](",
        "vec2(-1,-1),vec2(3,-1),vec2(-1,3));\n",
        "void main(){gl_Position=vec4(positions[gl_VertexID],0,1);}"};
    const GLchar *fragment[] = {"#version 330 core\n", "out vec4 co", "lor;\n", "ignored", "void ma",
        "in()", "{", "color=vec4(", "0,1,0,1", ");}invalid tokens"};
    const GLint lengths[] = {-1, -1, -1, 0, -1, 4, -1, -1, -1, 3};
    GLuint vs = compile(GL_VERTEX_SHADER, 3, vertex, NULL);
    GLuint fs = compile(GL_FRAGMENT_SHADER, 10, fragment, lengths);
    GLuint program = glCreateProgram();
    glAttachShader(program, vs);
    glAttachShader(program, fs);
    glLinkProgram(program);
    GLint linked;
    glGetProgramiv(program, GL_LINK_STATUS, &linked);
    CHECK(linked == GL_TRUE);
    glUseProgram(program);
    GLuint vao;
    glGenVertexArrays(1, &vao);
    glBindVertexArray(vao);
    glViewport(0, 0, 16, 16);
    glClearColor(1, 0, 0, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    GLubyte pixels[16 * 16][4];
    glReadPixels(0, 0, 16, 16, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    CHECK(glGetError() == GL_NO_ERROR);
    for (int i = 0; i < 16 * 16; ++i) {
        CHECK(pixels[i][0] == 0 && pixels[i][1] == 255 && pixels[i][2] == 0 && pixels[i][3] == 255);
    }
    glDeleteVertexArrays(1, &vao);
    glDeleteProgram(program);
    glDeleteShader(vs);
    glDeleteShader(fs);
    CHECK(eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    CHECK(eglDestroyContext(display, context) && eglDestroySurface(display, surface) && eglTerminate(display));
    puts("multi-string desktop GLSL: 256/256 green pixels");
    return 0;
}
