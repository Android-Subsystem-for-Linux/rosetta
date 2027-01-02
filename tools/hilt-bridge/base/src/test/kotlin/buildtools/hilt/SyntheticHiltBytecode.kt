package buildtools.hilt

import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Label
import org.objectweb.asm.MethodVisitor
import org.objectweb.asm.Opcodes

/** Synthetic Hilt 2.61 `Hilt_*` class bytecode builders for [FeatureHiltBytecodeRewriterTest]. */
object SyntheticHiltBytecode {
    fun standardHiltBaseClass(
        hiltName: String,
        targetName: String,
        injectorName: String,
        injectMethodName: String,
        optionalInject: Boolean,
        storeComponentInLocal: Boolean = false,
    ): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS or ClassWriter.COMPUTE_FRAMES)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            hiltName,
            null,
            "java/lang/Object",
            null,
        )
        cw.visitField(Opcodes.ACC_PRIVATE, "injected", "Z", null, null).visitEnd()
        cw.visitField(
            Opcodes.ACC_PRIVATE or Opcodes.ACC_FINAL,
            "comp",
            "Ljava/lang/Object;",
            null,
            null,
        ).visitEnd()
        emitStandardBoilerplateMethods(cw, hiltName)
        emitStandardInjectMethod(
            cw = cw,
            hiltName = hiltName,
            targetName = targetName,
            injectorName = injectorName,
            injectMethodName = injectMethodName,
            optionalInject = optionalInject,
            storeComponentInLocal = storeComponentInLocal,
        )
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun broadcastReceiverHiltClass(
        hiltName: String,
        targetName: String,
        injectorName: String,
        injectMethodName: String,
    ): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            hiltName,
            null,
            "java/lang/Object",
            null,
        )
        cw.visitField(Opcodes.ACC_PRIVATE or Opcodes.ACC_VOLATILE, "injected", "Z", null, null)
            .visitEnd()
        cw.visitField(
            Opcodes.ACC_PRIVATE or Opcodes.ACC_FINAL,
            "injectedLock",
            "Ljava/lang/Object;",
            null,
            null,
        ).visitEnd()
        emitBroadcastReceiverInject(cw, hiltName, targetName, injectorName, injectMethodName)
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun viewModelFactoryHiltClass(
        hiltName: String,
        defaultFactoryMethod: String,
        ownerParamDesc: String,
        optionalInject: Boolean,
    ): ByteArray {
        val factoryDesc = "Landroidx/lifecycle/ViewModelProvider\$Factory;"
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            hiltName,
            null,
            "java/lang/Object",
            null,
        )
        cw.visitField(Opcodes.ACC_PUBLIC, "parentUsesHilt", "Z", null, null).visitEnd()

        val mv = cw.visitMethod(
            Opcodes.ACC_PUBLIC,
            "getDefaultViewModelProviderFactory",
            "()$factoryDesc",
            null,
            null,
        )
        mv.visitCode()
        val hiltBranch = Label()
        if (optionalInject) {
            mv.visitVarInsn(Opcodes.ALOAD, 0)
            mv.visitFieldInsn(Opcodes.GETFIELD, hiltName, "parentUsesHilt", "Z")
            mv.visitJumpInsn(Opcodes.IFNE, hiltBranch)
            mv.visitInsn(Opcodes.ACONST_NULL)
            mv.visitInsn(Opcodes.ARETURN)
        }
        mv.visitLabel(hiltBranch)
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitMethodInsn(
            Opcodes.INVOKESTATIC,
            "dagger/hilt/android/internal/lifecycle/DefaultViewModelFactories",
            defaultFactoryMethod,
            "($ownerParamDesc$factoryDesc)$factoryDesc",
            false,
        )
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitMaxs(3, 1)
        mv.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun stubBridgeClass(owner: String, recorderHolder: String): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, owner, null, "java/lang/Object", null)
        val mv = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC,
            "inject",
            "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Class;)V",
            null,
            null,
        )
        mv.visitCode()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitVarInsn(Opcodes.ALOAD, 1)
        mv.visitVarInsn(Opcodes.ALOAD, 2)
        mv.visitMethodInsn(
            Opcodes.INVOKESTATIC,
            recorderHolder,
            "recordInjectCall",
            "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Class;)V",
            false,
        )
        mv.visitInsn(Opcodes.RETURN)
        mv.visitMaxs(3, 3)
        mv.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun unsafeCastsClass(): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC,
            "dagger/hilt/internal/UnsafeCasts",
            null,
            "java/lang/Object",
            null,
        )
        val mv = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC,
            "unsafeCast",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
            null,
            null,
        )
        mv.visitCode()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitInsn(Opcodes.ARETURN)
        mv.visitMaxs(1, 1)
        mv.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun emptySubclass(name: String, superName: String): ByteArray {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, name, null, superName, null)
        val init = cw.visitMethod(Opcodes.ACC_PUBLIC, "<init>", "()V", null, null)
        init.visitCode()
        init.visitVarInsn(Opcodes.ALOAD, 0)
        init.visitMethodInsn(Opcodes.INVOKESPECIAL, superName, "<init>", "()V", false)
        init.visitInsn(Opcodes.RETURN)
        init.visitMaxs(1, 1)
        init.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun emitStandardBoilerplateMethods(cw: ClassWriter, hiltName: String) {
        val init = cw.visitMethod(Opcodes.ACC_PUBLIC, "<init>", "()V", null, null)
        init.visitCode()
        init.visitVarInsn(Opcodes.ALOAD, 0)
        init.visitMethodInsn(Opcodes.INVOKESPECIAL, "java/lang/Object", "<init>", "()V", false)
        init.visitVarInsn(Opcodes.ALOAD, 0)
        init.visitTypeInsn(Opcodes.NEW, "java/lang/Object")
        init.visitInsn(Opcodes.DUP)
        init.visitMethodInsn(Opcodes.INVOKESPECIAL, "java/lang/Object", "<init>", "()V", false)
        init.visitFieldInsn(Opcodes.PUTFIELD, hiltName, "comp", "Ljava/lang/Object;")
        init.visitInsn(Opcodes.RETURN)
        init.visitMaxs(0, 0)
        init.visitEnd()

        val genComp = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_FINAL,
            "generatedComponent",
            "()Ljava/lang/Object;",
            null,
            null,
        )
        genComp.visitCode()
        genComp.visitVarInsn(Opcodes.ALOAD, 0)
        genComp.visitFieldInsn(Opcodes.GETFIELD, hiltName, "comp", "Ljava/lang/Object;")
        genComp.visitInsn(Opcodes.ARETURN)
        genComp.visitMaxs(0, 0)
        genComp.visitEnd()
    }

    private fun emitStandardInjectMethod(
        cw: ClassWriter,
        hiltName: String,
        targetName: String,
        injectorName: String,
        injectMethodName: String,
        optionalInject: Boolean,
        storeComponentInLocal: Boolean,
    ) {
        val inject = cw.visitMethod(Opcodes.ACC_PUBLIC, "inject", "()V", null, null)
        inject.visitCode()
        val endLabel = Label()
        if (optionalInject) {
            inject.visitVarInsn(Opcodes.ALOAD, 0)
            inject.visitFieldInsn(Opcodes.GETFIELD, hiltName, "injected", "Z")
            inject.visitJumpInsn(Opcodes.IFNE, endLabel)
        }
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitFieldInsn(Opcodes.GETFIELD, hiltName, "injected", "Z")
        inject.visitJumpInsn(Opcodes.IFNE, endLabel)
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitInsn(Opcodes.ICONST_1)
        inject.visitFieldInsn(Opcodes.PUTFIELD, hiltName, "injected", "Z")
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitMethodInsn(
            Opcodes.INVOKEVIRTUAL,
            hiltName,
            "generatedComponent",
            "()Ljava/lang/Object;",
            false,
        )
        if (storeComponentInLocal) {
            inject.visitVarInsn(Opcodes.ASTORE, 1)
            inject.visitVarInsn(Opcodes.ALOAD, 1)
            inject.visitTypeInsn(Opcodes.CHECKCAST, injectorName)
            inject.visitVarInsn(Opcodes.ALOAD, 0)
            inject.visitTypeInsn(Opcodes.CHECKCAST, targetName)
        } else {
            emitUnsafeCastInjectorCallArgs(inject, injectorName, targetName)
        }
        inject.visitMethodInsn(
            Opcodes.INVOKEINTERFACE,
            injectorName,
            injectMethodName,
            "(L$targetName;)V",
            true,
        )
        inject.visitLabel(endLabel)
        inject.visitInsn(Opcodes.RETURN)
        inject.visitMaxs(0, 0)
        inject.visitEnd()
    }

    private fun emitBroadcastReceiverInject(
        cw: ClassWriter,
        hiltName: String,
        targetName: String,
        injectorName: String,
        injectMethodName: String,
    ) {
        val inject = cw.visitMethod(
            Opcodes.ACC_PROTECTED,
            "inject",
            "(Landroid/content/Context;)V",
            null,
            null,
        )
        inject.visitCode()
        val endLabel = Label()
        val afterInner = Label()
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitFieldInsn(Opcodes.GETFIELD, hiltName, "injected", "Z")
        inject.visitJumpInsn(Opcodes.IFNE, endLabel)
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitFieldInsn(Opcodes.GETFIELD, hiltName, "injectedLock", "Ljava/lang/Object;")
        inject.visitInsn(Opcodes.DUP)
        inject.visitVarInsn(Opcodes.ASTORE, 2)
        inject.visitInsn(Opcodes.MONITORENTER)
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitFieldInsn(Opcodes.GETFIELD, hiltName, "injected", "Z")
        inject.visitJumpInsn(Opcodes.IFNE, afterInner)
        inject.visitVarInsn(Opcodes.ALOAD, 1)
        inject.visitMethodInsn(
            Opcodes.INVOKESTATIC,
            "dagger/hilt/android/internal/managers/BroadcastReceiverComponentManager",
            "generatedComponent",
            "(Landroid/content/Context;)Ljava/lang/Object;",
            false,
        )
        emitUnsafeCastInjectorCallArgs(inject, injectorName, targetName)
        inject.visitMethodInsn(
            Opcodes.INVOKEINTERFACE,
            injectorName,
            injectMethodName,
            "(L$targetName;)V",
            true,
        )
        inject.visitVarInsn(Opcodes.ALOAD, 0)
        inject.visitInsn(Opcodes.ICONST_1)
        inject.visitFieldInsn(Opcodes.PUTFIELD, hiltName, "injected", "Z")
        inject.visitLabel(afterInner)
        inject.visitVarInsn(Opcodes.ALOAD, 2)
        inject.visitInsn(Opcodes.MONITOREXIT)
        inject.visitLabel(endLabel)
        inject.visitInsn(Opcodes.RETURN)
        inject.visitMaxs(4, 3)
        inject.visitEnd()
    }

    private fun emitUnsafeCastInjectorCallArgs(
        mv: MethodVisitor,
        injectorName: String,
        targetName: String,
    ) {
        mv.visitTypeInsn(Opcodes.CHECKCAST, injectorName)
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitMethodInsn(
            Opcodes.INVOKESTATIC,
            "dagger/hilt/internal/UnsafeCasts",
            "unsafeCast",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
            false,
        )
        mv.visitTypeInsn(Opcodes.CHECKCAST, targetName)
    }
}
