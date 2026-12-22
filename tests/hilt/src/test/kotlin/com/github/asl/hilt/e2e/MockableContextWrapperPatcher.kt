package com.github.asl.hilt.e2e

import java.nio.file.Files
import java.nio.file.Path
import java.util.jar.JarEntry
import java.util.jar.JarFile
import java.util.jar.JarOutputStream
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassVisitor
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Label
import org.objectweb.asm.MethodVisitor
import org.objectweb.asm.Opcodes

/**
 * Test-only bytecode patcher producing a minimal runtime override JAR derived from
 * `mockable_android_jar`:
 * - `android.content.ContextWrapper`: retains its `base` [android.content.Context] and forwards
 *   `getBaseContext()` / `getApplicationContext()` so Hilt's `final`
 *   `ViewComponentManager.FragmentContextWrapper` preserves its host Activity/Application chain.
 * - `android.view.inspector.WindowInspector` & `android.app.ActivityThread`: supply a headless
 *   window list and process `Application` so `AppGlobals.application` runs its real resolution path
 *   under pure JVM tests.
 */
object MockableContextWrapperPatcher {
    private const val OWNER = "android/content/ContextWrapper"
    private const val CONTEXT_DESC = "Landroid/content/Context;"
    private const val APPLICATION_OWNER = "android/app/Application"
    private const val APPLICATION_DESC = "Landroid/app/Application;"
    private const val ACTIVITY_THREAD_OWNER = "android/app/ActivityThread"
    private const val WINDOW_INSPECTOR_OWNER = "android/view/inspector/WindowInspector"
    private const val FIELD_NAME = "mTestBase"

    @JvmStatic
    fun main(args: Array<String>) {
        require(args.size == 2) {
            "Usage: MockableContextWrapperPatcher <mockable_android.jar> <out.jar>"
        }
        val inputJar = Path.of(args[0])
        val outputJar = Path.of(args[1])

        val rawBytes = JarFile(inputJar.toFile()).use { jar ->
            val entry = requireNotNull(jar.getJarEntry("$OWNER.class")) {
                "Missing $OWNER.class in $inputJar"
            }
            jar.getInputStream(entry).use { it.readBytes() }
        }

        val patched = patchContextWrapper(rawBytes)
        Files.createDirectories(outputJar.toAbsolutePath().parent)
        JarOutputStream(Files.newOutputStream(outputJar)).use { jos ->
            jos.putNextEntry(JarEntry("$OWNER.class"))
            jos.write(patched)
            jos.closeEntry()
            jos.putNextEntry(JarEntry("$WINDOW_INSPECTOR_OWNER.class"))
            jos.write(emitWindowInspector())
            jos.closeEntry()
            jos.putNextEntry(JarEntry("$ACTIVITY_THREAD_OWNER.class"))
            jos.write(emitActivityThread())
            jos.closeEntry()
        }
    }

    private fun patchContextWrapper(raw: ByteArray): ByteArray {
        val cr = ClassReader(raw)
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS or ClassWriter.COMPUTE_FRAMES)
        cr.accept(
            object : ClassVisitor(Opcodes.ASM9, cw) {
                override fun visit(
                    version: Int,
                    access: Int,
                    name: String,
                    signature: String?,
                    superName: String?,
                    interfaces: Array<String>?,
                ) {
                    super.visit(version, access, name, signature, superName, interfaces)
                    cv.visitField(Opcodes.ACC_PRIVATE, FIELD_NAME, CONTEXT_DESC, null, null)
                        .visitEnd()
                }

                override fun visitMethod(
                    access: Int,
                    name: String,
                    descriptor: String,
                    signature: String?,
                    exceptions: Array<String>?,
                ): MethodVisitor? = when {
                    name == "<init>" && descriptor == "($CONTEXT_DESC)V" -> {
                        emitInit(cv.visitMethod(access, name, descriptor, signature, exceptions))
                        null
                    }

                    name == "attachBaseContext" && descriptor == "($CONTEXT_DESC)V" -> {
                        emitAttach(cv.visitMethod(access, name, descriptor, signature, exceptions))
                        null
                    }

                    name == "getBaseContext" && descriptor == "()$CONTEXT_DESC" -> {
                        emitGetBase(cv.visitMethod(access, name, descriptor, signature, exceptions))
                        null
                    }

                    name == "getApplicationContext" && descriptor == "()$CONTEXT_DESC" -> {
                        emitGetApp(cv.visitMethod(access, name, descriptor, signature, exceptions))
                        null
                    }

                    else -> super.visitMethod(access, name, descriptor, signature, exceptions)
                }
            },
            ClassReader.SKIP_FRAMES,
        )
        return cw.toByteArray()
    }

    private fun emitInit(mv: MethodVisitor) {
        mv.visitCode()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitMethodInsn(Opcodes.INVOKESPECIAL, "android/content/Context", "<init>", "()V", false)
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitVarInsn(Opcodes.ALOAD, 1)
        mv.visitFieldInsn(Opcodes.PUTFIELD, OWNER, FIELD_NAME, CONTEXT_DESC)
        mv.visitInsn(Opcodes.RETURN)
        mv.visitMaxs(0, 0)
        mv.visitEnd()
    }

    private fun emitAttach(mv: MethodVisitor) {
        mv.visitCode()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitVarInsn(Opcodes.ALOAD, 1)
        mv.visitFieldInsn(Opcodes.PUTFIELD, OWNER, FIELD_NAME, CONTEXT_DESC)
        mv.visitInsn(Opcodes.RETURN)
        mv.visitMaxs(0, 0)
        mv.visitEnd()
    }

    private fun emitGetBase(mv: MethodVisitor) {
        mv.visitCode()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitFieldInsn(Opcodes.GETFIELD, OWNER, FIELD_NAME, CONTEXT_DESC)
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitMaxs(0, 0)
        mv.visitEnd()
    }

    private fun emitGetApp(mv: MethodVisitor) {
        val isNull = Label()
        mv.visitCode()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitFieldInsn(Opcodes.GETFIELD, OWNER, FIELD_NAME, CONTEXT_DESC)
        mv.visitJumpInsn(Opcodes.IFNULL, isNull)
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitFieldInsn(Opcodes.GETFIELD, OWNER, FIELD_NAME, CONTEXT_DESC)
        mv.visitMethodInsn(
            Opcodes.INVOKEVIRTUAL,
            "android/content/Context",
            "getApplicationContext",
            "()$CONTEXT_DESC",
            false,
        )
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitLabel(isNull)
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitMaxs(0, 0)
        mv.visitEnd()
    }

    private fun emitWindowInspector(): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS or ClassWriter.COMPUTE_FRAMES)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_FINAL,
            WINDOW_INSPECTOR_OWNER,
            null,
            "java/lang/Object",
            null,
        )
        val mv = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC,
            "getGlobalWindowViews",
            "()Ljava/util/List;",
            null,
            null,
        )
        mv.visitCode()
        mv.visitMethodInsn(
            Opcodes.INVOKESTATIC,
            "java/util/Collections",
            "emptyList",
            "()Ljava/util/List;",
            false,
        )
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitMaxs(0, 0)
        mv.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun emitActivityThread(): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS or ClassWriter.COMPUTE_FRAMES)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_FINAL,
            ACTIVITY_THREAD_OWNER,
            null,
            "java/lang/Object",
            null,
        )
        cw.visitField(
            Opcodes.ACC_PRIVATE or Opcodes.ACC_STATIC or Opcodes.ACC_FINAL,
            "APP",
            APPLICATION_DESC,
            null,
            null,
        ).visitEnd()

        val clinit = cw.visitMethod(Opcodes.ACC_STATIC, "<clinit>", "()V", null, null)
        clinit.visitCode()
        clinit.visitTypeInsn(Opcodes.NEW, APPLICATION_OWNER)
        clinit.visitInsn(Opcodes.DUP)
        clinit.visitMethodInsn(Opcodes.INVOKESPECIAL, APPLICATION_OWNER, "<init>", "()V", false)
        clinit.visitFieldInsn(Opcodes.PUTSTATIC, ACTIVITY_THREAD_OWNER, "APP", APPLICATION_DESC)
        clinit.visitInsn(Opcodes.RETURN)
        clinit.visitMaxs(0, 0)
        clinit.visitEnd()

        val mv = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC,
            "currentApplication",
            "()$APPLICATION_DESC",
            null,
            null,
        )
        mv.visitCode()
        mv.visitFieldInsn(Opcodes.GETSTATIC, ACTIVITY_THREAD_OWNER, "APP", APPLICATION_DESC)
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitMaxs(0, 0)
        mv.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }
}
