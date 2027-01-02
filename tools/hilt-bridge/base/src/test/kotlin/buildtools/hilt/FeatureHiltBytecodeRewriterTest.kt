package buildtools.hilt

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Label
import org.objectweb.asm.Opcodes
import org.objectweb.asm.tree.ClassNode
import org.objectweb.asm.tree.MethodInsnNode
import org.objectweb.asm.tree.TypeInsnNode

class FeatureHiltBytecodeRewriterTest {
    private class ByteMapClassLoader(
        private val classes: Map<String, ByteArray>,
        parent: ClassLoader = FeatureHiltBytecodeRewriterTest::class.java.classLoader,
    ) : ClassLoader(parent) {
        override fun findClass(name: String): Class<*> {
            val bytes = classes[name] ?: return super.findClass(name)
            return defineClass(name, bytes, 0, bytes.size)
        }
    }

    @Test
    fun rewritesAllEntryPointPatternsToThreeArgHookAndPreservesTargetClassForUnannotatedSubclass() {
        val hook = HookSpec("test/hook/StubBridge", "inject")
        val targetTypes = listOf("Activity", "Fragment", "View", "Service")

        for (kind in targetTypes) {
            val targetName = "sample/Feature$kind"
            val unannotatedChildName = "sample/ChildFeature$kind"
            val hiltName = "sample/Hilt_Feature$kind"
            val injectorName = "sample/Feature${kind}_GeneratedInjector"
            val injectMethod = "injectFeature$kind"

            val rawHilt = SyntheticHiltBytecode.standardHiltBaseClass(
                hiltName = hiltName,
                targetName = targetName,
                injectorName = injectorName,
                injectMethodName = injectMethod,
                optionalInject = false,
            )
            val rewritten = FeatureHiltBytecodeRewriter.rewriteIfNeeded(
                classBytes = rawHilt,
                injectorHook = hook,
                viewModelFactoryHook = null,
            )

            assertNoGeneratedInjectorReference(rewritten, "inject", "()V")
            assertHasStaticCall(
                rewritten,
                "inject",
                "()V",
                "test/hook/StubBridge",
                "inject",
                "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Class;)V",
            )

            // Execute rewritten class WITHOUT *_GeneratedInjector on the classpath using an
            // unannotated subclass so we verify LDC passes the declared Hilt target class.
            recordedInjectCalls.clear()
            val loader = ByteMapClassLoader(
                mapOf(
                    "test.hook.StubBridge" to SyntheticHiltBytecode.stubBridgeClass(
                        owner = "test/hook/StubBridge",
                        recorderHolder = FeatureHiltBytecodeRewriterTest::class.java.name
                            .replace('.', '/'),
                    ),
                    "dagger.hilt.internal.UnsafeCasts" to SyntheticHiltBytecode.unsafeCastsClass(),
                    hiltName.replace('/', '.') to rewritten,
                    targetName.replace('/', '.') to
                        SyntheticHiltBytecode.emptySubclass(targetName, hiltName),
                    unannotatedChildName.replace('/', '.') to
                        SyntheticHiltBytecode.emptySubclass(unannotatedChildName, targetName),
                ),
            )
            val targetClass = loader.loadClass(targetName.replace('/', '.'))
            val instance = loader.loadClass(unannotatedChildName.replace('/', '.'))
                .getDeclaredConstructor()
                .newInstance()
            val expectedBaseComp = instance.javaClass
                .getMethod("generatedComponent")
                .invoke(instance)

            val injectFn = instance.javaClass.getMethod("inject")
            injectFn.invoke(instance)
            injectFn.invoke(instance)

            assertEquals("Expected single inject call for $kind", 1, recordedInjectCalls.size)
            assertSame(expectedBaseComp, recordedInjectCalls[0].first)
            assertSame(instance, recordedInjectCalls[0].second)
            assertSame(targetClass, recordedInjectCalls[0].third)
        }
    }

    @Test
    fun rewritesAlternateLocalVariablePatternViaSourceInterpreterDataflow() {
        val hook = HookSpec("test/hook/StubBridge", "inject")
        val rawHilt = SyntheticHiltBytecode.standardHiltBaseClass(
            hiltName = "sample/Hilt_LocalPattern",
            targetName = "sample/LocalPattern",
            injectorName = "sample/LocalPattern_GeneratedInjector",
            injectMethodName = "injectLocalPattern",
            optionalInject = true,
            storeComponentInLocal = true,
        )
        val rewritten = FeatureHiltBytecodeRewriter.rewriteIfNeeded(
            classBytes = rawHilt,
            injectorHook = hook,
            viewModelFactoryHook = null,
        )
        assertNoGeneratedInjectorReference(rewritten, "inject", "()V")
        assertHasStaticCall(
            rewritten,
            "inject",
            "()V",
            "test/hook/StubBridge",
            "inject",
            "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Class;)V",
        )
    }

    @Test
    fun rewritesBroadcastReceiverInjectWithContextAndPreservesLock() {
        val hook = HookSpec("test/hook/StubBridge", "inject")
        val rawHilt = SyntheticHiltBytecode.broadcastReceiverHiltClass(
            hiltName = "sample/Hilt_FeatureReceiver",
            targetName = "sample/FeatureReceiver",
            injectorName = "sample/FeatureReceiver_GeneratedInjector",
            injectMethodName = "injectFeatureReceiver",
        )
        val rewritten = FeatureHiltBytecodeRewriter.rewriteIfNeeded(
            classBytes = rawHilt,
            injectorHook = hook,
            viewModelFactoryHook = null,
        )

        assertNoGeneratedInjectorReference(rewritten, "inject", "(Landroid/content/Context;)V")
        assertHasStaticCall(
            rewritten,
            "inject",
            "(Landroid/content/Context;)V",
            "test/hook/StubBridge",
            "inject",
            "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Class;)V",
        )

        val cn = ClassNode(Opcodes.ASM9)
        ClassReader(rewritten).accept(cn, 0)
        val injectMethod = cn.methods.first {
            it.name == "inject" && it.desc == "(Landroid/content/Context;)V"
        }
        val opcodes = buildList {
            var cur = injectMethod.instructions.first
            while (cur != null) {
                add(cur.opcode)
                cur = cur.next
            }
        }
        assertTrue(Opcodes.MONITORENTER in opcodes)
        assertTrue(Opcodes.MONITOREXIT in opcodes)
    }

    @Test
    fun rewritesViewModelFactoryHookToTwoArgWithoutCallingGeneratedComponent() {
        val vmHook = HookSpec("test/hook/StubBridge", "wrapViewModelFactory")
        for ((kind, factoryMethod, paramDesc) in listOf(
            Triple("Activity", "getActivityFactory", "Landroidx/activity/ComponentActivity;"),
            Triple("Fragment", "getFragmentFactory", "Landroidx/fragment/app/Fragment;"),
        )) {
            val raw = SyntheticHiltBytecode.viewModelFactoryHiltClass(
                hiltName = "sample/Hilt_Vm$kind",
                defaultFactoryMethod = factoryMethod,
                ownerParamDesc = paramDesc,
                optionalInject = true,
            )
            val rewritten = FeatureHiltBytecodeRewriter.rewriteIfNeeded(
                classBytes = raw,
                injectorHook = null,
                viewModelFactoryHook = vmHook,
            )

            val cn = ClassNode(Opcodes.ASM9)
            ClassReader(rewritten).accept(cn, 0)
            val method = cn.methods.first { it.name == "getDefaultViewModelProviderFactory" }
            val methodCalls = buildList {
                var cur = method.instructions.first
                while (cur != null) {
                    if (cur is MethodInsnNode) add(cur)
                    cur = cur.next
                }
            }
            val hookCalls = methodCalls.filter {
                it.owner == "test/hook/StubBridge" && it.name == "wrapViewModelFactory"
            }
            assertEquals("Expected exactly 1 hook call for $kind", 1, hookCalls.size)
            assertEquals(
                "(Landroidx/lifecycle/ViewModelProvider\$Factory;Ljava/lang/Object;)" +
                    "Landroidx/lifecycle/ViewModelProvider\$Factory;",
                hookCalls[0].desc,
            )
            assertFalse(
                "2-arg hook must not invoke generatedComponent()",
                methodCalls.any { it.name == "generatedComponent" },
            )
        }
    }

    @Test
    fun failsFastOnMergedBranchInjectorReceiverProducer() {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC,
            "sample/Hilt_Merged",
            null,
            "java/lang/Object",
            null,
        )
        cw.visitField(Opcodes.ACC_PUBLIC, "flag", "Z", null, null).visitEnd()
        val mv = cw.visitMethod(Opcodes.ACC_PROTECTED, "inject", "()V", null, null)
        mv.visitCode()
        val elseBranch = Label()
        val join = Label()
        mv.visitVarInsn(Opcodes.ALOAD, 0)
        mv.visitFieldInsn(Opcodes.GETFIELD, "sample/Hilt_Merged", "flag", "Z")
        mv.visitJumpInsn(Opcodes.IFEQ, elseBranch)
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitTypeInsn(Opcodes.CHECKCAST, "sample/Merged_GeneratedInjector")
        mv.visitJumpInsn(Opcodes.GOTO, join)
        mv.visitLabel(elseBranch)
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitTypeInsn(Opcodes.CHECKCAST, "sample/Merged_GeneratedInjector")
        mv.visitLabel(join)
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitMethodInsn(
            Opcodes.INVOKEINTERFACE,
            "sample/Merged_GeneratedInjector",
            "injectMerged",
            "(Lsample/Merged;)V",
            true,
        )
        mv.visitInsn(Opcodes.RETURN)
        mv.visitMaxs(2, 1)
        mv.visitEnd()
        cw.visitEnd()

        try {
            FeatureHiltBytecodeRewriter.rewriteIfNeeded(
                classBytes = cw.toByteArray(),
                injectorHook = HookSpec("test/hook/StubBridge", "inject"),
                viewModelFactoryHook = null,
            )
            fail("Expected IllegalStateException for merged receiver producers")
        } catch (expected: IllegalStateException) {
            assertTrue(expected.message.orEmpty().contains("merged producers"))
        }
    }

    @Test
    fun failsFastOnUnexpectedGeneratedInjectorCallPattern() {
        val cw = ClassWriter(ClassWriter.COMPUTE_MAXS)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC,
            "sample/Hilt_Broken",
            null,
            "java/lang/Object",
            null,
        )
        val mv = cw.visitMethod(Opcodes.ACC_PROTECTED, "inject", "()V", null, null)
        mv.visitCode()
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitInsn(Opcodes.ACONST_NULL)
        mv.visitMethodInsn(
            Opcodes.INVOKEINTERFACE,
            "sample/Broken_GeneratedInjector",
            "injectBroken",
            "(Lsample/Broken;)V",
            true,
        )
        mv.visitInsn(Opcodes.RETURN)
        mv.visitMaxs(2, 1)
        mv.visitEnd()
        cw.visitEnd()

        try {
            FeatureHiltBytecodeRewriter.rewriteIfNeeded(
                classBytes = cw.toByteArray(),
                injectorHook = HookSpec("test/hook/StubBridge", "inject"),
                viewModelFactoryHook = null,
            )
            fail("Expected IllegalStateException for unmatched *_GeneratedInjector call pattern")
        } catch (expected: IllegalStateException) {
            assertTrue(expected.message.orEmpty().contains("Broken_GeneratedInjector"))
        }
    }

    @Test
    fun leavesNonHiltClassesUntouched() {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC,
            "sample/RegularClass",
            null,
            "java/lang/Object",
            null,
        )
        cw.visitEnd()
        val raw = cw.toByteArray()
        val out = FeatureHiltBytecodeRewriter.rewriteIfNeeded(
            classBytes = raw,
            injectorHook = HookSpec("test/hook/StubBridge", "inject"),
            viewModelFactoryHook = HookSpec("test/hook/StubBridge", "wrapViewModelFactory"),
        )
        assertSame(raw, out)
    }

    private fun assertNoGeneratedInjectorReference(
        bytes: ByteArray,
        methodName: String,
        desc: String,
    ) {
        val cn = ClassNode(Opcodes.ASM9)
        ClassReader(bytes).accept(cn, 0)
        val method = cn.methods.first { it.name == methodName && it.desc == desc }
        var cur = method.instructions.first
        while (cur != null) {
            if (cur is TypeInsnNode) {
                assertFalse(
                    "Unexpected TypeInsn referencing *_GeneratedInjector: ${cur.desc}",
                    cur.desc.endsWith("_GeneratedInjector"),
                )
            }
            if (cur is MethodInsnNode) {
                assertFalse(
                    "Unexpected MethodInsn referencing *_GeneratedInjector: ${cur.owner}",
                    cur.owner.endsWith("_GeneratedInjector"),
                )
            }
            cur = cur.next
        }
    }

    private fun assertHasStaticCall(
        bytes: ByteArray,
        methodName: String,
        desc: String,
        expectedOwner: String,
        expectedName: String,
        expectedDesc: String,
    ) {
        val cn = ClassNode(Opcodes.ASM9)
        ClassReader(bytes).accept(cn, 0)
        val method = cn.methods.first { it.name == methodName && it.desc == desc }
        var found = false
        var cur = method.instructions.first
        while (cur != null) {
            if (cur is MethodInsnNode &&
                cur.opcode == Opcodes.INVOKESTATIC &&
                cur.owner == expectedOwner &&
                cur.name == expectedName &&
                cur.desc == expectedDesc
            ) {
                found = true
            }
            cur = cur.next
        }
        assertTrue("Missing expected INVOKESTATIC $expectedOwner.$expectedName$expectedDesc", found)
    }

    companion object {
        private val recordedInjectCalls: MutableList<Triple<Any?, Any?, Class<*>?>> =
            mutableListOf()

        // Invoked by ASM-generated synthetic bytecode in SyntheticHiltBytecode.
        @Suppress("unused")
        @JvmStatic
        fun recordInjectCall(baseComp: Any?, target: Any?, targetClass: Class<*>?) {
            recordedInjectCalls.add(Triple(baseComp, target, targetClass))
        }
    }
}
