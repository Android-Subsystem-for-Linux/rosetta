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
 * Test-only bytecode patcher producing a single-class JAR for `android.content.ContextWrapper`
 * derived from `mockable_android_jar` that retains its `base` [android.content.Context] and
 * forwards `getBaseContext()` / `getApplicationContext()`. Required on pure JVM so Hilt's `final`
 * `ViewComponentManager.FragmentContextWrapper` preserves its host Activity/Application chain.
 */
object MockableContextWrapperPatcher {
    private const val OWNER = "android/content/ContextWrapper"
    private const val CONTEXT_DESC = "Landroid/content/Context;"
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
}
