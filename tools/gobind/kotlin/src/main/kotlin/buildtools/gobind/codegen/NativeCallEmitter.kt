package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE
import buildtools.gobind.codegen.KotlinEmitterHelpers.REFERENCE
import buildtools.gobind.codegen.KotlinEmitterHelpers.decodeScalarExpr
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.codegen.KotlinEmitterHelpers.hasWireArgs
import buildtools.gobind.codegen.KotlinEmitterHelpers.isWireParam
import buildtools.gobind.codegen.KotlinEmitterHelpers.isWireType
import buildtools.gobind.codegen.KotlinEmitterHelpers.jnaScalarType
import buildtools.gobind.codegen.KotlinEmitterHelpers.sanitizeKdoc
import buildtools.gobind.codegen.WireCodecEmitter.decodeBufferExpr
import buildtools.gobind.codegen.WireCodecEmitter.encodeBufferValue
import buildtools.gobind.codegen.WireCodecEmitter.encodedSizeExpr
import buildtools.gobind.codegen.WireCodecEmitter.sumEncodedSizeExpr
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Param
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.TypeRef
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.ParameterSpec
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
                    index.kotlinType(param.type, directBuffer = param.directBuffer),
                ).build(),
            )
        }
        if (fn.hasReturnType()) {
            builder.returns(index.kotlinType(fn.returnType))
        }

        val body = if (fn.hasContext) {
            buildAsyncCallBody(index, fn, nativeClass, hasReceiver)
        } else {
            buildSyncCallBody(index, fn, nativeClass, hasReceiver)
        }
        return builder.addCode(body).build()
    }

    private fun buildExternalNativeFun(fn: Function, hasReceiver: Boolean): FunSpec {
        val builder = FunSpec.builder("gobind_m${fn.methodId}")
            .addAnnotation(JvmStatic::class)
            .addModifiers(KModifier.EXTERNAL)
        if (fn.hasContext) {
            builder.addParameter("callId", LONG)
        }
        if (hasReceiver) {
            builder.addParameter("handle", LONG)
        }
        for ((idx, param) in fn.paramsList.withIndex()) {
            if (param.directBuffer) {
                builder.addParameter("p${idx}Addr", LONG)
                builder.addParameter("p${idx}Len", INT)
            } else if (!isWireParam(param)) {
                builder.addParameter("p$idx", jnaScalarType(param.type))
            }
        }
        if (hasWireArgs(fn)) {
            builder.addParameter("argsAddr", LONG)
            builder.addParameter("argsLen", INT)
        }
        if (fn.hasContext) {
            builder.returns(LONG)
        } else {
            builder.addParameter("frameAddr", LONG)
            builder.returns(INT)
        }
        return builder.build()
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

        val decodeBlock = buildAsyncDecodeBlock(index, fn)
        val needsCancelClose = fn.hasReturnType() && (
            fn.returnType.kindCase == TypeRef.KindCase.HANDLE ||
                fn.returnType.kindCase == TypeRef.KindCase.IFACE
            )

        val startBody = buildAsyncStartBody(index, fn, nativeClass, hasReceiver)
        val prefix = if (fn.hasReturnType()) "return " else ""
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

    private fun buildAsyncDecodeBlock(index: ModuleIndex, fn: Function): CodeBlock {
        if (!fn.hasReturnType()) {
            return CodeBlock.of("{ _, _ -> }")
        }
        val ref = fn.returnType
        if (!isWireType(ref)) {
            return CodeBlock.of(
                "{ __gobind_scalar, _ -> %L }",
                decodeScalarExpr(CodeBlock.of("__gobind_scalar"), ref, index),
            )
        }
        return when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
                Primitive.STRING -> CodeBlock.of(
                    "{ _, __gobind_buf -> %T.readUtf8(__gobind_buf) }",
                    index.goCallFrame,
                )

                Primitive.BYTES -> CodeBlock.of(
                    "{ _, __gobind_buf -> %T.readRawBytes(__gobind_buf) }",
                    index.goCallFrame,
                )

                else -> throw IllegalArgumentException(
                    "Unexpected wire primitive: ${ref.primitive}",
                )
            }

            TypeRef.KindCase.RECORD -> CodeBlock.of(
                "{ _, __gobind_buf -> %T.decodeFrom(%T(__gobind_buf)) }",
                index.record(ref.record).className,
                index.goBufferReader,
            )

            TypeRef.KindCase.SLICE -> CodeBlock.of(
                "{ _, __gobind_buf -> val __gobind_r = %T(__gobind_buf); %L }",
                index.goBufferReader,
                decodeBufferExpr(
                    CodeBlock.of("__gobind_r"),
                    ref,
                    index,
                ),
            )

            else -> throw IllegalArgumentException("Unexpected wire return kind: ${ref.kindCase}")
        }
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

    private fun addNativeInvokeExpr(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
        callIdExpr: String?,
        frameExpr: String?,
        assignVar: String?,
    ) {
        val lhs = if (assignVar != null) "val $assignVar = " else ""
        val callExpr = buildNativeCallExpr(
            index,
            fn,
            nativeClass,
            hasReceiver,
            callIdExpr,
            frameExpr,
        )
        if (!hasWireArgs(fn)) {
            body.add("%L%L\n", lhs, callExpr)
            return
        }
        val sizeTerms = fn.paramsList
            .filter(::isWireParam)
            .map { encodedSizeExpr(CodeBlock.of("%N", it.kotlinName), it.type, index) }
        body.addStatement("val __gobind_wireSize = %L", sumEncodedSizeExpr(sizeTerms))
        val frameArg = frameExpr ?: "null"
        body.add("%L%T.withWireInput(\n", lhs, index.goCallFrame)
        body.indent()
        body.add("%L,\n", frameArg)
        body.add("__gobind_wireSize,\n")
        body.add("{ __gobind_w ->\n")
        body.indent()
        for (param in fn.paramsList) {
            if (isWireParam(param)) {
                body.add(
                    encodeBufferValue(
                        writerName = "__gobind_w",
                        valueCode = CodeBlock.of("%N", param.kotlinName),
                        ref = param.type,
                    ),
                )
            }
        }
        body.unindent()
        body.add("},\n")
        body.unindent()
        body.add(") { __gobind_inAddr, __gobind_inLen ->\n")
        body.indent()
        body.add("%L\n", callExpr)
        body.unindent()
        body.add("}\n")
    }

    private fun buildNativeCallExpr(
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
        callIdExpr: String?,
        frameExpr: String?,
    ): CodeBlock {
        val args = collectNativeCallArgs(index, fn, hasReceiver, callIdExpr, frameExpr)
        val out = CodeBlock.builder()
        out.add("%T.gobind_m%L(", nativeClass, fn.methodId)
        for ((i, arg) in args.withIndex()) {
            if (i > 0) {
                out.add(", ")
            }
            out.add("%L", arg)
        }
        out.add(")")
        return out.build()
    }

    private fun collectNativeCallArgs(
        index: ModuleIndex,
        fn: Function,
        hasReceiver: Boolean,
        callIdExpr: String?,
        frameExpr: String?,
    ): List<CodeBlock> = buildList {
        if (callIdExpr != null) {
            add(CodeBlock.of("%N", callIdExpr))
        }
        if (hasReceiver) {
            add(CodeBlock.of("__gobind_recv"))
        }
        for ((idx, param) in fn.paramsList.withIndex()) {
            if (param.directBuffer) {
                add(CodeBlock.of("__gobind_ptr_%L", idx))
                add(CodeBlock.of("__gobind_len_%L", idx))
            } else if (!isWireParam(param)) {
                add(scalarNativeArg(index, idx, param))
            }
        }
        if (hasWireArgs(fn)) {
            add(CodeBlock.of("__gobind_inAddr"))
            add(CodeBlock.of("__gobind_inLen"))
        }
        if (frameExpr != null) {
            add(CodeBlock.of("%N.addr", frameExpr))
        }
    }

    private fun scalarNativeArg(index: ModuleIndex, idx: Int, param: Param): CodeBlock =
        when (param.type.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (param.type.primitive) {
                Primitive.BOOL -> CodeBlock.of(
                    "if (%N) 1.toByte() else 0.toByte()",
                    param.kotlinName,
                )

                Primitive.INT32 -> CodeBlock.of("%N", param.kotlinName)

                Primitive.UINT32 -> CodeBlock.of("%N.toInt()", param.kotlinName)

                Primitive.INT64 -> CodeBlock.of("%N", param.kotlinName)

                Primitive.UINT64 -> CodeBlock.of("%N.toLong()", param.kotlinName)

                Primitive.FLOAT32 -> CodeBlock.of("%N", param.kotlinName)

                Primitive.FLOAT64 -> CodeBlock.of("%N", param.kotlinName)

                Primitive.STRING, Primitive.BYTES,
                Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED, null,
                -> throw IllegalArgumentException("Not a scalar param: ${param.type.primitive}")
            }

            TypeRef.KindCase.HANDLE -> CodeBlock.of("__gobind_h_%L", idx)

            TypeRef.KindCase.IFACE -> CodeBlock.of(
                "%T.insertKotlinHandle(%N)",
                index.goRuntime,
                param.kotlinName,
            )

            TypeRef.KindCase.RECORD,
            TypeRef.KindCase.SLICE,
            TypeRef.KindCase.KIND_NOT_SET,
            null,
            ->
                throw IllegalArgumentException("Not a scalar param kind: ${param.type.kindCase}")
        }

    private fun addSyncReturnDecodeStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        fn: Function,
    ) {
        if (!fn.hasReturnType()) {
            body.addStatement(
                "%T.checkSyncStatus(__gobind_status, __gobind_frame)",
                index.goRuntime,
            )
            return
        }
        val ref = fn.returnType
        if (!isWireType(ref)) {
            body.addStatement(
                "%T.checkSyncStatus(__gobind_status, __gobind_frame)",
                index.goRuntime,
            )
            body.addStatement(
                "return %L",
                decodeScalarExpr(CodeBlock.of("__gobind_frame.readScalar()"), ref, index),
            )
            return
        }
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
                Primitive.STRING -> body.addStatement(
                    "return %T.takeSyncString(__gobind_status, __gobind_frame)",
                    index.goRuntime,
                )

                Primitive.BYTES -> body.addStatement(
                    "return %T.takeSyncBytes(__gobind_status, __gobind_frame)",
                    index.goRuntime,
                )

                else -> throw IllegalArgumentException(
                    "Unexpected wire primitive: ${ref.primitive}",
                )
            }

            TypeRef.KindCase.RECORD -> body.addStatement(
                "return %T.takeSyncRecord(__gobind_status, __gobind_frame) { %T.decodeFrom(it) }",
                index.goRuntime,
                index.record(ref.record).className,
            )

            TypeRef.KindCase.SLICE -> body.addStatement(
                "return %T.takeSyncRecord(__gobind_status, __gobind_frame) { __gobind_r -> %L }",
                index.goRuntime,
                decodeBufferExpr(CodeBlock.of("__gobind_r"), ref, index),
            )

            else -> throw IllegalArgumentException("Unexpected wire return kind: ${ref.kindCase}")
        }
    }

    private fun hasIfaceParam(fn: Function): Boolean =
        fn.paramsList.any { it.type.kindCase == TypeRef.KindCase.IFACE }
}
