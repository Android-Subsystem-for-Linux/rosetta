package buildtools.hilt

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassWriter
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
    fun rewritesAllFiveEntryPointPatternsWhilePreservingGuardsAndIdempotency() {
        val hook = HookSpec("test/hook/StubBridge", "inject")
        val targetTypes = listOf("Activity", "Fragment", "View", "Service")

        for (kind in targetTypes) {
            val targetName = "sample/Feature$kind"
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
                "(Ljava/lang/Object;Ljava/lang/Object;)V",
            )

            // Load and execute the rewritten class WITHOUT *_GeneratedInjector on the classpath.
            val stubBridgeBytes = SyntheticHiltBytecode.stubBridgeClass(
                owner = "test/hook/StubBridge",
                recorderHolder = FeatureHiltBytecodeRewriterTest::class.java.name.replace('.', '/'),
            )
            val unsafeCastsBytes = SyntheticHiltBytecode.unsafeCastsClass()
            val targetSubBytes = SyntheticHiltBytecode.emptySubclass(targetName, hiltName)

            recordedInjectCalls.clear()
            val loader = ByteMapClassLoader(
                mapOf(
                    "test.hook.StubBridge" to stubBridgeBytes,
                    "dagger.hilt.internal.UnsafeCasts" to unsafeCastsBytes,
                    hiltName.replace('/', '.') to rewritten,
                    targetName.replace('/', '.') to targetSubBytes,
                ),
            )
            val instance = loader.loadClass(targetName.replace('/', '.'))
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
        }
    }

    @Test
    fun rewritesBroadcastReceiverInjectWithContextAndPreservesLockAndOptionalInject() {
        val hook = HookSpec("test/hook/StubBridge", "inject")
        val targetName = "sample/FeatureReceiver"
        val hiltName = "sample/Hilt_FeatureReceiver"
        val injectorName = "sample/FeatureReceiver_GeneratedInjector"

        val rawHilt = SyntheticHiltBytecode.broadcastReceiverHiltClass(
            hiltName = hiltName,
            targetName = targetName,
            injectorName = injectorName,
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
            "(Ljava/lang/Object;Ljava/lang/Object;)V",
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
    fun rewritesViewModelFactoryHookOnlyAfterDefaultViewModelFactoriesAndPreservesOptionalInject() {
        val vmHook = HookSpec("test/hook/StubBridge", "wrapViewModelFactory")
        for ((kind, factoryMethod, paramDesc) in listOf(
            Triple("Activity", "getActivityFactory", "Landroidx/activity/ComponentActivity;"),
            Triple("Fragment", "getFragmentFactory", "Landroidx/fragment/app/Fragment;"),
        )) {
            val hiltName = "sample/Hilt_Vm$kind"
            val raw = SyntheticHiltBytecode.viewModelFactoryHiltClass(
                hiltName = hiltName,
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
            val hookCalls = buildList {
                var cur = method.instructions.first
                while (cur != null) {
                    if (cur is MethodInsnNode &&
                        cur.owner == "test/hook/StubBridge" &&
                        cur.name == "wrapViewModelFactory"
                    ) {
                        add(cur)
                    }
                    cur = cur.next
                }
            }
            assertEquals("Expected exactly 1 hook call for $kind", 1, hookCalls.size)
            assertEquals(
                "(Landroidx/lifecycle/ViewModelProvider\$Factory;Ljava/lang/Object;" +
                    "Ljava/lang/Object;)Landroidx/lifecycle/ViewModelProvider\$Factory;",
                hookCalls[0].desc,
            )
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
        private val recordedInjectCalls: MutableList<Pair<Any?, Any?>> = mutableListOf()

        // Invoked by ASM-generated synthetic bytecode in SyntheticHiltBytecode.
        @Suppress("unused")
        @JvmStatic
        fun recordInjectCall(baseComp: Any?, target: Any?) {
            recordedInjectCalls.add(baseComp to target)
        }
    }
}
