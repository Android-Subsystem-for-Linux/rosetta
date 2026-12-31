package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE
import buildtools.gobind.codegen.KotlinEmitterHelpers.REFERENCE
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.codegen.KotlinEmitterHelpers.sanitizeKdoc
import buildtools.gobind.codegen.NativeInvokeEmitter.addNativeInvokeExpr
import buildtools.gobind.codegen.NativeInvokeEmitter.addSyncReturnDecodeStmts
import buildtools.gobind.codegen.NativeInvokeEmitter.buildAsyncDecodeBlock
import buildtools.gobind.codegen.NativeInvokeEmitter.buildExternalNativeFun
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Param
import buildtools.gobind.ir.TypeRef
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.ParameterSpec
import com.squareup.kotlinpoet.THROWABLE
import com.squareup.kotlinpoet.TypeSpec

/** Emits package-level `GobindNative.kt` JNA Direct Mapping holders and Kotlin→Go call bodies. */
internal object NativeCallEmitter {
    fun emitGobindNative(index: ModuleIndex, pkg: Package): FileSpec {
        val obj = TypeSpec.objectBuilder("GobindNative")
            .addModifiers(KModifier.INTERNAL)
            .addInitializerBlock(
                CodeBlock.of(
                    "%T.register(GobindNative::class.java, %T.nativeLibrary)\n",
                    NATIVE,
                    index.gobindModule,
                ),
            )
            .addFunction(FunSpec.builder("ensureLoaded").build())
        for (fn in pkg.functionsList) {
            obj.addFunction(buildExternalNativeFun(fn, hasReceiver = false))
        }
        for (handle in pkg.handlesList) {
            for (m in handle.methodsList) {
                obj.addFunction(buildExternalNativeFun(m, hasReceiver = true))
            }
        }
        for (iface in pkg.interfacesList) {
            if (!iface.usedGoToKotlin) {
                continue
            }
            for (m in iface.methodsList) {
                obj.addFunction(buildExternalNativeFun(m, hasReceiver = true))
            }
        }
        return fileSpecBuilder(pkg.kotlinPackage, "GobindNative")
            .addType(obj.build())
            .build()
    }

    fun buildNativeCallableFun(
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
        isOverride: Boolean,
    ): FunSpec {
        val builder = FunSpec.builder(fn.kotlinName)
        if (isOverride) {
            builder.addModifiers(KModifier.OVERRIDE)
        }
        if (fn.hasContext) {
            builder.addModifiers(KModifier.SUSPEND)
        }
        if (!isOverride && fn.doc.isNotBlank()) {
            builder.addKdoc("%L\n", sanitizeKdoc(fn.doc))
        }
        for (param in fn.paramsList) {
            builder.addParameter(
                ParameterSpec.builder(
                    param.kotlinName,
                    index.kotlinType(
                        param.type,
                        directBuffer = param.directBuffer,
                        ownedBuffer = param.ownedBuffer,
                    ),
                ).build(),
            )
        }
        if (fn.hasReturnType()) {
            builder.returns(
                index.kotlinType(fn.returnType, ownedBuffer = fn.returnOwnedBuffer),
            )
        }

        val body = if (fn.hasContext) {
            buildAsyncCallBody(index, fn, nativeClass, hasReceiver)
        } else {
            buildSyncCallBody(index, fn, nativeClass, hasReceiver)
        }
        return builder.addCode(body).build()
    }

    private fun buildSyncCallBody(
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
    ): CodeBlock {
        val body = CodeBlock.builder()
        if (hasIfaceParam(fn)) {
            body.addStatement("%T.ensureLoaded()", nativeClass)
        }
        addDirectBufferPrepStmts(body, index, fn)

        val fencedTargets = collectFencedTargets(fn, hasReceiver)
        if (fencedTargets.isNotEmpty()) {
            body.beginControlFlow("try")
        }
        addBorrowHandleStmts(body, fn, hasReceiver)

        val ownedParams = indexedOwnedParams(fn)
        for ((idx, param) in ownedParams) {
            body.addStatement(
                "val __gobind_ptr_%L = %N.borrowAddressAndRetain()",
                idx,
                param.kotlinName,
            )
            body.addStatement("val __gobind_len_%L = %N.size", idx, param.kotlinName)
            body.beginControlFlow("try")
        }

        body.addStatement("val __gobind_frame = %T.acquire()", index.goCallFrame)
        body.beginControlFlow("try")
        addNativeInvokeExpr(
            body = body,
            index = index,
            fn = fn,
            nativeClass = nativeClass,
            hasReceiver = hasReceiver,
            callIdExpr = null,
            frameExpr = "__gobind_frame",
            assignVar = "__gobind_status",
        )
        addSyncReturnDecodeStmts(body, index, fn)
        body.nextControlFlow("finally")
        body.addStatement("__gobind_frame.release()")
        body.endControlFlow()

        for ((_, param) in ownedParams.asReversed()) {
            body.nextControlFlow("finally")
            body.addStatement("%N.releaseBorrow()", param.kotlinName)
            body.endControlFlow()
        }

        if (fencedTargets.isNotEmpty()) {
            body.nextControlFlow("finally")
            for (target in fencedTargets) {
                body.addStatement("%T.reachabilityFence(%L)", REFERENCE, target)
            }
            body.endControlFlow()
        }
        return body.build()
    }

    private fun buildAsyncCallBody(
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
    ): CodeBlock {
        val body = CodeBlock.builder()
        body.addStatement("%T.ensureLoaded()", nativeClass)

        val ownedParams = indexedOwnedParams(fn)
        addAsyncOwnedBufferPrepStmts(body, ownedParams)

        val startBody = buildAsyncStartBody(index, fn, nativeClass, hasReceiver)
        val prefix = if (fn.hasReturnType()) "return " else ""
        if (fn.returnOwnedBuffer) {
            body.add("%L%T.awaitGoCallOwned(\n", prefix, index.goRuntime)
            body.indent()
        } else {
            val decodeBlock = buildAsyncDecodeBlock(index, fn)
            val needsCancelClose = fn.hasReturnType() && (
                fn.returnType.kindCase == TypeRef.KindCase.HANDLE ||
                    fn.returnType.kindCase == TypeRef.KindCase.IFACE
                )
            if (fn.hasReturnType() && fn.returnType.kindCase == TypeRef.KindCase.IFACE) {
                body.add(
                    "%L%T.awaitGoCall<%T>(\n",
                    prefix,
                    index.goRuntime,
                    index.iface(fn.returnType.iface).proxyClassName,
                )
            } else {
                body.add("%L%T.awaitGoCall(\n", prefix, index.goRuntime)
            }
            body.indent()
            body.add("decode = %L,\n", decodeBlock)
            if (needsCancelClose) {
                body.add("onCancelValue = { it.close() },\n")
            }
        }
        if (ownedParams.isNotEmpty()) {
            addOnFinallyArg(body, ownedParams)
        }
        body.add("start = { __gobind_callId ->\n")
        body.indent()
        body.add(startBody)
        body.unindent()
        body.add("},\n")
        body.unindent()
        body.add(")\n")
        return body.build()
    }

    private fun buildAsyncStartBody(
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
    ): CodeBlock {
        val body = CodeBlock.builder()
        addDirectBufferPrepStmts(body, index, fn)
        val fencedTargets = collectFencedTargets(fn, hasReceiver)
        if (fencedTargets.isNotEmpty()) {
            body.beginControlFlow("try")
        }
        addBorrowHandleStmts(body, fn, hasReceiver)
        addNativeInvokeExpr(
            body = body,
            index = index,
            fn = fn,
            nativeClass = nativeClass,
            hasReceiver = hasReceiver,
            callIdExpr = "__gobind_callId",
            frameExpr = null,
            assignVar = null,
        )
        if (fencedTargets.isNotEmpty()) {
            body.nextControlFlow("finally")
            for (target in fencedTargets) {
                body.addStatement("%T.reachabilityFence(%L)", REFERENCE, target)
            }
            body.endControlFlow()
        }
        return body.build()
    }

    private fun indexedOwnedParams(fn: Function): List<IndexedValue<Param>> =
        fn.paramsList.withIndex().filter { it.value.ownedBuffer }

    private fun addAsyncOwnedBufferPrepStmts(
        body: CodeBlock.Builder,
        ownedParams: List<IndexedValue<Param>>,
    ) {
        for ((pos, indexed) in ownedParams.withIndex()) {
            val (idx, param) = indexed
            if (pos == 0) {
                body.addStatement(
                    "val __gobind_ptr_%L = %N.borrowAddressAndRetain()",
                    idx,
                    param.kotlinName,
                )
            } else {
                body.beginControlFlow("val __gobind_ptr_%L = try", idx)
                body.addStatement("%N.borrowAddressAndRetain()", param.kotlinName)
                body.nextControlFlow("catch (__gobind_err: %T)", THROWABLE)
                addReleaseBorrowsStmts(body, ownedParams.subList(0, pos))
                body.addStatement("throw __gobind_err")
                body.endControlFlow()
            }
            body.addStatement("val __gobind_len_%L = %N.size", idx, param.kotlinName)
        }
    }

    private fun addOnFinallyArg(body: CodeBlock.Builder, ownedParams: List<IndexedValue<Param>>) {
        if (ownedParams.size == 1) {
            body.add("onFinally = { %N.releaseBorrow() },\n", ownedParams[0].value.kotlinName)
            return
        }
        body.add("onFinally = {\n")
        body.indent()
        addReleaseBorrowsStmts(body, ownedParams)
        body.unindent()
        body.add("},\n")
    }

    private fun addReleaseBorrowsStmts(
        body: CodeBlock.Builder,
        params: List<IndexedValue<Param>>,
    ) {
        val reversed = params.asReversed()
        if (reversed.size == 1) {
            body.addStatement("%N.releaseBorrow()", reversed[0].value.kotlinName)
            return
        }
        body.beginControlFlow("try")
        body.addStatement("%N.releaseBorrow()", reversed[0].value.kotlinName)
        body.nextControlFlow("finally")
        addReleaseBorrowsStmts(body, params.subList(0, params.size - 1))
        body.endControlFlow()
    }

    private fun addDirectBufferPrepStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        fn: Function,
    ) {
        for ((idx, param) in fn.paramsList.withIndex()) {
            if (param.directBuffer) {
                body.addStatement(
                    "val __gobind_ptr_%L = %T.directBufferAddr(%N, %S)",
                    idx,
                    index.goCallFrame,
                    param.kotlinName,
                    param.kotlinName,
                )
                body.addStatement("val __gobind_len_%L = %N.remaining()", idx, param.kotlinName)
            }
        }
    }

    private fun collectFencedTargets(fn: Function, hasReceiver: Boolean): List<CodeBlock> =
        buildList {
            if (hasReceiver) {
                add(CodeBlock.of("this"))
            }
            for (param in fn.paramsList) {
                if (param.directBuffer || param.type.kindCase == TypeRef.KindCase.HANDLE) {
                    add(CodeBlock.of("%N", param.kotlinName))
                }
            }
        }

    private fun addBorrowHandleStmts(body: CodeBlock.Builder, fn: Function, hasReceiver: Boolean) {
        if (hasReceiver) {
            body.addStatement("val __gobind_recv = this.borrowHandle()")
        }
        for ((idx, param) in fn.paramsList.withIndex()) {
            if (param.type.kindCase == TypeRef.KindCase.HANDLE) {
                body.addStatement("val __gobind_h_%L = %N.borrowHandle()", idx, param.kotlinName)
            }
        }
    }

    private fun hasIfaceParam(fn: Function): Boolean =
        fn.paramsList.any { it.type.kindCase == TypeRef.KindCase.IFACE }
}
