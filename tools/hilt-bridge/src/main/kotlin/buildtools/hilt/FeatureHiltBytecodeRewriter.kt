package buildtools.hilt

import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.tree.AbstractInsnNode
import org.objectweb.asm.tree.ClassNode
import org.objectweb.asm.tree.InsnList
import org.objectweb.asm.tree.MethodInsnNode
import org.objectweb.asm.tree.MethodNode
import org.objectweb.asm.tree.TypeInsnNode
import org.objectweb.asm.tree.VarInsnNode

/**
 * Surgical ASM rewriter for Hilt-generated `Hilt_*` base classes.
 *
 * 1. When `injectorHook` is set, rewrites only the 5-instruction `*_GeneratedInjector` call site
 *    inside `inject()` and `inject(Context)` so Hilt's idempotency flags, synchronization locks,
 *    `@OptionalInject` guards, `isInEditMode()`, and `wasInjectedByHilt()` stay intact.
 * 2. When `viewModelFactoryHook` is set, wraps the return value of
 *    `DefaultViewModelFactories.get{Activity,Fragment}Factory(...)` inside
 *    `getDefaultViewModelProviderFactory()` with zero extra local variables and zero frame delta.
 */
object FeatureHiltBytecodeRewriter {
    private const val HILT_CLASS_PREFIX = "Hilt_"
    private const val GENERATED_INJECTOR_SUFFIX = "_GeneratedInjector"
    private const val UNSAFE_CASTS_OWNER = "dagger/hilt/internal/UnsafeCasts"
    private const val UNSAFE_CAST_DESC = "(Ljava/lang/Object;)Ljava/lang/Object;"
    private const val DEFAULT_VM_FACTORIES_OWNER =
        "dagger/hilt/android/internal/lifecycle/DefaultViewModelFactories"
    private const val GENERATED_COMPONENT_MANAGER_OWNER =
        "dagger/hilt/internal/GeneratedComponentManager"
    private const val VM_FACTORY_DESC = "Landroidx/lifecycle/ViewModelProvider\$Factory;"
    private const val GET_DEFAULT_VM_FACTORY_NAME = "getDefaultViewModelProviderFactory"
    private const val GET_DEFAULT_VM_FACTORY_DESC = "()$VM_FACTORY_DESC"
    private const val INJECT_HOOK_DESC = "(Ljava/lang/Object;Ljava/lang/Object;)V"
    private const val VM_FACTORY_HOOK_DESC =
        "(${VM_FACTORY_DESC}Ljava/lang/Object;Ljava/lang/Object;)$VM_FACTORY_DESC"

    private val INJECT_METHOD_DESCS = setOf("()V", "(Landroid/content/Context;)V")
    private val DEFAULT_VM_FACTORY_METHODS = setOf("getActivityFactory", "getFragmentFactory")

    fun rewriteIfNeeded(
        classBytes: ByteArray,
        injectorHook: HookSpec?,
        viewModelFactoryHook: HookSpec?,
    ): ByteArray {
        if (injectorHook == null && viewModelFactoryHook == null) return classBytes

        val reader = ClassReader(classBytes)
        val simpleName = reader.className.substringAfterLast('/')
        if (!simpleName.startsWith(HILT_CLASS_PREFIX)) return classBytes

        val classNode = ClassNode(Opcodes.ASM9)
        reader.accept(classNode, 0)

        var modified = false
        for (method in classNode.methods) {
            if (injectorHook != null &&
                method.name == "inject" &&
                method.desc in INJECT_METHOD_DESCS
            ) {
                if (rewriteInjectCallSites(classNode.name, method, injectorHook)) {
                    modified = true
                }
            }
            if (viewModelFactoryHook != null &&
                method.name == GET_DEFAULT_VM_FACTORY_NAME &&
                method.desc == GET_DEFAULT_VM_FACTORY_DESC
            ) {
                if (rewriteViewModelFactory(method, viewModelFactoryHook)) {
                    modified = true
                }
            }
        }
        if (!modified) return classBytes

        val writer = ClassWriter(ClassWriter.COMPUTE_MAXS)
        classNode.accept(writer)
        return writer.toByteArray()
    }

    private fun rewriteInjectCallSites(
        className: String,
        method: MethodNode,
        hook: HookSpec,
    ): Boolean {
        val insns = method.instructions
        val invokeNodes = mutableListOf<MethodInsnNode>()
        var cursor = insns.first
        while (cursor != null) {
            if (cursor is MethodInsnNode &&
                cursor.opcode == Opcodes.INVOKEINTERFACE &&
                cursor.owner.endsWith(GENERATED_INJECTOR_SUFFIX) &&
                cursor.name.startsWith("inject")
            ) {
                invokeNodes += cursor
            }
            cursor = cursor.next
        }
        if (invokeNodes.isEmpty()) return false

        for (invoke in invokeNodes) {
            val targetInternalName = parseSingleObjectArgInternalName(invoke.desc)
                ?: error(
                    "Unexpected *_GeneratedInjector descriptor '${invoke.desc}' in " +
                        "$className.${method.name}${method.desc}",
                )
            val checkcastInjector = findInjectorCheckcastBefore(invoke, targetInternalName)
                ?: error(
                    "Unable to match Hilt *_GeneratedInjector 5-instruction call site for " +
                        "${invoke.owner}.${invoke.name}${invoke.desc} in " +
                        "$className.${method.name}${method.desc}",
                )
            insns.remove(checkcastInjector)
            insns.set(
                invoke,
                MethodInsnNode(
                    Opcodes.INVOKESTATIC,
                    hook.ownerInternalName,
                    hook.methodName,
                    INJECT_HOOK_DESC,
                    false,
                ),
            )
        }
        return true
    }

    private fun findInjectorCheckcastBefore(
        invoke: MethodInsnNode,
        targetInternalName: String,
    ): TypeInsnNode? {
        var prev = previousRealInsn(invoke) ?: return null

        // Optional `CHECKCAST <target>` emitted by javac after UnsafeCasts.<Target>unsafeCast(this)
        // or direct cast `(Target) this`.
        if (prev is TypeInsnNode &&
            prev.opcode == Opcodes.CHECKCAST &&
            prev.desc == targetInternalName
        ) {
            prev = previousRealInsn(prev) ?: return null
        }

        // Optional `INVOKESTATIC dagger/hilt/internal/UnsafeCasts.unsafeCast(Object)Object`.
        if (prev is MethodInsnNode &&
            prev.opcode == Opcodes.INVOKESTATIC &&
            prev.owner == UNSAFE_CASTS_OWNER &&
            prev.name == "unsafeCast" &&
            prev.desc == UNSAFE_CAST_DESC
        ) {
            prev = previousRealInsn(prev) ?: return null
        }

        // Expect `ALOAD 0` (`this`).
        if (prev !is VarInsnNode || prev.opcode != Opcodes.ALOAD || prev.`var` != 0) {
            return null
        }

        // Expect `CHECKCAST <pkg>/<Name>_GeneratedInjector`.
        val injectorCast = previousRealInsn(prev) ?: return null
        return if (injectorCast is TypeInsnNode &&
            injectorCast.opcode == Opcodes.CHECKCAST &&
            injectorCast.desc == invoke.owner
        ) {
            injectorCast
        } else {
            null
        }
    }

    private fun rewriteViewModelFactory(method: MethodNode, hook: HookSpec): Boolean {
        val insns = method.instructions
        val factoryCalls = mutableListOf<MethodInsnNode>()
        var cursor = insns.first
        while (cursor != null) {
            if (cursor is MethodInsnNode &&
                cursor.opcode == Opcodes.INVOKESTATIC &&
                cursor.owner == DEFAULT_VM_FACTORIES_OWNER &&
                cursor.name in DEFAULT_VM_FACTORY_METHODS &&
                cursor.desc.endsWith(")$VM_FACTORY_DESC")
            ) {
                factoryCalls += cursor
            }
            cursor = cursor.next
        }
        if (factoryCalls.isEmpty()) return false

        for (call in factoryCalls) {
            val wrapper = InsnList().apply {
                add(VarInsnNode(Opcodes.ALOAD, 0))
                add(VarInsnNode(Opcodes.ALOAD, 0))
                add(
                    MethodInsnNode(
                        Opcodes.INVOKEINTERFACE,
                        GENERATED_COMPONENT_MANAGER_OWNER,
                        "generatedComponent",
                        "()Ljava/lang/Object;",
                        true,
                    ),
                )
                add(
                    MethodInsnNode(
                        Opcodes.INVOKESTATIC,
                        hook.ownerInternalName,
                        hook.methodName,
                        VM_FACTORY_HOOK_DESC,
                        false,
                    ),
                )
            }
            insns.insert(call, wrapper)
        }
        return true
    }

    private fun previousRealInsn(node: AbstractInsnNode): AbstractInsnNode? {
        var cur = node.previous
        while (cur != null && cur.opcode < 0) {
            cur = cur.previous
        }
        return cur
    }

    private fun parseSingleObjectArgInternalName(desc: String): String? {
        if (!desc.startsWith("(L") || !desc.endsWith(";)V")) return null
        val inner = desc.substring(2, desc.length - 3)
        return inner.takeIf { it.isNotEmpty() && ';' !in it }
    }
}
