package buildtools.hilt

import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.objectweb.asm.tree.ClassNode
import org.objectweb.asm.tree.InsnList
import org.objectweb.asm.tree.LdcInsnNode
import org.objectweb.asm.tree.MethodInsnNode
import org.objectweb.asm.tree.MethodNode
import org.objectweb.asm.tree.TypeInsnNode
import org.objectweb.asm.tree.VarInsnNode
import org.objectweb.asm.tree.analysis.Analyzer
import org.objectweb.asm.tree.analysis.Frame
import org.objectweb.asm.tree.analysis.SourceInterpreter
import org.objectweb.asm.tree.analysis.SourceValue

/**
 * Surgical ASM rewriter for Hilt-generated `Hilt_*` base classes.
 *
 * 1. When `injectorHook` is set, uses ASM `SourceInterpreter` dataflow analysis to locate the
 *    unique `CHECKCAST *_GeneratedInjector` producer feeding each `*_GeneratedInjector.inject*`
 *    call site inside `inject()` and `inject(Context)`, removes the cast, pushes the exact
 *    `<TargetClass>.class` constant, and redirects to the 3-arg static hook
 *    `(Object baseComponent, Object target, Class<?> targetClass)V`.
 * 2. When `viewModelFactoryHook` is set, wraps the return value of
 *    `DefaultViewModelFactories.get{Activity,Fragment}Factory(...)` inside
 *    `getDefaultViewModelProviderFactory()` with the 2-arg static hook
 *    `(ViewModelProvider.Factory baseFactory, Object owner)ViewModelProvider.Factory`.
 */
object FeatureHiltBytecodeRewriter {
    private const val HILT_CLASS_PREFIX = "Hilt_"
    private const val GENERATED_INJECTOR_SUFFIX = "_GeneratedInjector"
    private const val DEFAULT_VM_FACTORIES_OWNER =
        "dagger/hilt/android/internal/lifecycle/DefaultViewModelFactories"
    private const val VM_FACTORY_DESC = "Landroidx/lifecycle/ViewModelProvider\$Factory;"
    private const val GET_DEFAULT_VM_FACTORY_NAME = "getDefaultViewModelProviderFactory"
    private const val GET_DEFAULT_VM_FACTORY_DESC = "()$VM_FACTORY_DESC"
    private const val INJECT_HOOK_DESC = "(Ljava/lang/Object;Ljava/lang/Object;Ljava/lang/Class;)V"
    private const val VM_FACTORY_HOOK_DESC =
        "(${VM_FACTORY_DESC}Ljava/lang/Object;)$VM_FACTORY_DESC"

    private val INJECT_METHOD_DESCS = setOf("()V", "(Landroid/content/Context;)V")
    private val DEFAULT_VM_FACTORY_METHODS = setOf("getActivityFactory", "getFragmentFactory")

    private data class InjectRewriteSite(
        val injectorCast: TypeInsnNode,
        val invoke: MethodInsnNode,
        val targetInternalName: String,
    )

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
        val invokeNodes = collectInjectorInvokes(insns)
        if (invokeNodes.isEmpty()) return false

        val frames = Analyzer(SourceInterpreter()).analyze(className, method)
        val sites = invokeNodes.map { invoke ->
            resolveInjectRewriteSite(className, method, insns, frames, invoke)
        }
        val uniqueCasts = sites.mapTo(HashSet()) { it.injectorCast }
        check(uniqueCasts.size == sites.size) {
            "Shared *_GeneratedInjector CHECKCAST across multiple call sites in " +
                "$className.${method.name}${method.desc}"
        }

        for (site in sites) {
            val replacement = InsnList().apply {
                add(LdcInsnNode(Type.getObjectType(site.targetInternalName)))
                add(
                    MethodInsnNode(
                        Opcodes.INVOKESTATIC,
                        hook.ownerInternalName,
                        hook.methodName,
                        INJECT_HOOK_DESC,
                        false,
                    ),
                )
            }
            insns.remove(site.injectorCast)
            insns.insertBefore(site.invoke, replacement)
            insns.remove(site.invoke)
        }
        return true
    }

    private fun collectInjectorInvokes(insns: InsnList): List<MethodInsnNode> {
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
        return invokeNodes
    }

    private fun resolveInjectRewriteSite(
        className: String,
        method: MethodNode,
        insns: InsnList,
        frames: Array<Frame<SourceValue>?>,
        invoke: MethodInsnNode,
    ): InjectRewriteSite {
        val targetInternalName = parseSingleObjectArgInternalName(invoke.desc)
            ?: error(
                "Unexpected *_GeneratedInjector descriptor '${invoke.desc}' in " +
                    "$className.${method.name}${method.desc}",
            )
        val frame = frames[insns.indexOf(invoke)]
            ?: error(
                "Unreachable *_GeneratedInjector call site ${invoke.owner}.${invoke.name} in " +
                    "$className.${method.name}${method.desc}",
            )
        check(frame.stackSize >= 2) {
            "Malformed stack depth ${frame.stackSize} at ${invoke.owner}.${invoke.name} in " +
                "$className.${method.name}${method.desc}"
        }
        val receiverSource = frame.getStack(frame.stackSize - 2)
        check(receiverSource.insns.size == 1) {
            "Expected unique CHECKCAST ${invoke.owner} producer (found " +
                "${receiverSource.insns.size} merged producers) in " +
                "$className.${method.name}${method.desc}"
        }
        val producer = receiverSource.insns.single()
        check(
            producer is TypeInsnNode &&
                producer.opcode == Opcodes.CHECKCAST &&
                producer.desc == invoke.owner,
        ) {
            "Expected CHECKCAST ${invoke.owner} producer for ${invoke.owner}.${invoke.name}, " +
                "found opcode=${producer.opcode} in $className.${method.name}${method.desc}"
        }
        return InjectRewriteSite(
            injectorCast = producer,
            invoke = invoke,
            targetInternalName = targetInternalName,
        )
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

    private fun parseSingleObjectArgInternalName(desc: String): String? {
        if (!desc.startsWith("(L") || !desc.endsWith(";)V")) return null
        val inner = desc.substring(2, desc.length - 3)
        return inner.takeIf { it.isNotEmpty() && ';' !in it }
    }
}
