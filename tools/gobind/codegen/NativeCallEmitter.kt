package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.codegen.KotlinEmitterHelpers.NATIVE
import buildtools.gobind.codegen.KotlinEmitterHelpers.POINTER
import buildtools.gobind.codegen.KotlinEmitterHelpers.REFERENCE
import buildtools.gobind.codegen.KotlinEmitterHelpers.decodeBufferExpr
import buildtools.gobind.codegen.KotlinEmitterHelpers.encodeBufferValue
import buildtools.gobind.codegen.KotlinEmitterHelpers.fileSpecBuilder
import buildtools.gobind.codegen.KotlinEmitterHelpers.hasAsyncNativeMethods
import buildtools.gobind.codegen.KotlinEmitterHelpers.hasWireArgs
import buildtools.gobind.codegen.KotlinEmitterHelpers.isWireParam
import buildtools.gobind.codegen.KotlinEmitterHelpers.jnaScalarType
import buildtools.gobind.codegen.KotlinEmitterHelpers.sanitizeKdoc
import buildtools.gobind.ir.Function
import buildtools.gobind.ir.Package
import buildtools.gobind.ir.Param
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.TypeRef
import com.squareup.kotlinpoet.BYTE_ARRAY
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FileSpec
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.LONG_ARRAY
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
        if (hasAsyncNativeMethods(pkg)) {
            obj.addFunction(FunSpec.builder("ensureLoaded").build())
        }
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
                builder.addParameter("p${idx}Ptr", POINTER.copy(nullable = true))
                builder.addParameter("p${idx}Len", INT)
            } else if (!isWireParam(param)) {
                builder.addParameter("p$idx", jnaScalarType(param.type))
            }
        }
        if (hasWireArgs(fn)) {
            builder.addParameter("args", BYTE_ARRAY.copy(nullable = true))
            builder.addParameter("argsLen", INT)
        }
        builder.addParameter("out3", LONG_ARRAY)
        return builder.build()
    }

    private fun buildSyncCallBody(
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
    ): CodeBlock {
        val body = CodeBlock.builder()
        for ((idx, param) in fn.paramsList.withIndex()) {
            if (param.directBuffer) {
                body.addStatement(
                    "val (__gobind_ptr_%L, __gobind_len_%L) = %T.directBufferPointer(%N, %S)",
                    idx,
                    idx,
                    index.goRuntime,
                    param.kotlinName,
                    param.kotlinName,
                )
            }
        }
        addWirePackingStmts(body, index, fn)
        body.addStatement("val __gobind_out3 = LongArray(3)")
        addNativeInvokeStmts(
            body = body,
            index = index,
            fn = fn,
            nativeClass = nativeClass,
            hasReceiver = hasReceiver,
            callIdExpr = null,
            out3Expr = "__gobind_out3",
        )
        addSyncReturnDecodeStmts(body, index, fn)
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
        addWirePackingStmts(body, index, fn)

        val decodeBlock = if (!fn.hasReturnType()) {
            CodeBlock.of("{ _ -> }")
        } else {
            val readerExpr = CodeBlock.of("%T(__gobind_raw)", index.goBufferReader)
            CodeBlock.of(
                "{ __gobind_raw -> %L }",
                decodeBufferExpr(readerExpr, fn.returnType, index),
            )
        }

        val needsCancelClose = fn.hasReturnType() && (
            fn.returnType.kindCase == TypeRef.KindCase.HANDLE ||
                fn.returnType.kindCase == TypeRef.KindCase.IFACE
            )

        val startBody = CodeBlock.builder()
        addNativeInvokeStmts(
            body = startBody,
            index = index,
            fn = fn,
            nativeClass = nativeClass,
            hasReceiver = hasReceiver,
            callIdExpr = "__gobind_callId",
            out3Expr = "__gobind_out3",
        )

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
        body.add("start = { __gobind_callId, __gobind_out3 ->\n")
        body.indent()
        body.add(startBody.build())
        body.unindent()
        body.add("},\n")
        body.unindent()
        body.add(")\n")
        return body.build()
    }

    private fun addWirePackingStmts(body: CodeBlock.Builder, index: ModuleIndex, fn: Function) {
        if (!hasWireArgs(fn)) {
            return
        }
        body.addStatement("val __gobind_writer = %T()", index.goBufferWriter)
        for (param in fn.paramsList) {
            if (isWireParam(param)) {
                body.add(
                    encodeBufferValue(
                        writerName = "__gobind_writer",
                        valueCode = CodeBlock.of("%N", param.kotlinName),
                        ref = param.type,
                        index = index,
                        cloneHandle = false,
                    ),
                )
            }
        }
        body.addStatement("val __gobind_args = __gobind_writer.toByteArray()")
    }

    private fun addNativeInvokeStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        fn: Function,
        nativeClass: ClassName,
        hasReceiver: Boolean,
        callIdExpr: String?,
        out3Expr: String,
    ) {
        val fencedTargets = ArrayList<CodeBlock>()
        if (hasReceiver) {
            fencedTargets += CodeBlock.of("this")
        }
        for (param in fn.paramsList) {
            if (param.directBuffer || param.type.kindCase == TypeRef.KindCase.HANDLE) {
                fencedTargets += CodeBlock.of("%N", param.kotlinName)
            }
        }
        val needsFence = fencedTargets.isNotEmpty()
        if (needsFence) {
            body.beginControlFlow("try")
        }
        if (hasReceiver) {
            body.addStatement("val __gobind_recv = this.borrowHandle()")
        }
        for ((idx, param) in fn.paramsList.withIndex()) {
            if (param.type.kindCase == TypeRef.KindCase.HANDLE) {
                body.addStatement("val __gobind_h_%L = %N.borrowHandle()", idx, param.kotlinName)
            }
        }

        val args = collectNativeCallArgs(index, fn, hasReceiver, callIdExpr, out3Expr)
        body.add("%T.gobind_m%L(", nativeClass, fn.methodId)
        for ((i, arg) in args.withIndex()) {
            if (i > 0) {
                body.add(", ")
            }
            body.add("%L", arg)
        }
        body.add(")\n")

        if (needsFence) {
            body.nextControlFlow("finally")
            for (target in fencedTargets) {
                body.addStatement("%T.reachabilityFence(%L)", REFERENCE, target)
            }
            body.endControlFlow()
        }
    }

    private fun collectNativeCallArgs(
        index: ModuleIndex,
        fn: Function,
        hasReceiver: Boolean,
        callIdExpr: String?,
        out3Expr: String,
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
            add(CodeBlock.of("if (__gobind_args.isEmpty()) null else __gobind_args"))
            add(CodeBlock.of("__gobind_args.size"))
        }
        add(CodeBlock.of("%N", out3Expr))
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

            TypeRef.KindCase.RECORD, TypeRef.KindCase.KIND_NOT_SET, null ->
                throw IllegalArgumentException("Not a scalar param kind: ${param.type.kindCase}")
        }

    private fun addSyncReturnDecodeStmts(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        fn: Function,
    ) {
        if (!fn.hasReturnType()) {
            body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
            return
        }
        val ref = fn.returnType
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> addSyncPrimitiveReturnDecode(body, index, ref.primitive)

            TypeRef.KindCase.RECORD -> body.addStatement(
                "return %T.decodeFrom(%T(%T.takeSyncBytes(__gobind_out3)))",
                index.record(ref.record).className,
                index.goBufferReader,
                index.goRuntime,
            )

            TypeRef.KindCase.HANDLE -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement(
                    "return %T(%T.requireHandle(__gobind_out3[1]))",
                    index.handle(ref.handle).className,
                    index.goRuntime,
                )
            }

            TypeRef.KindCase.IFACE -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement(
                    "return %T(%T.requireHandle(__gobind_out3[1]))",
                    index.iface(ref.iface).proxyClassName,
                    index.goRuntime,
                )
            }

            TypeRef.KindCase.KIND_NOT_SET, null ->
                throw IllegalArgumentException("Unset TypeRef kind")
        }
    }

    private fun addSyncPrimitiveReturnDecode(
        body: CodeBlock.Builder,
        index: ModuleIndex,
        primitive: Primitive,
    ) {
        when (primitive) {
            Primitive.BOOL -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return __gobind_out3[1] != 0L")
            }

            Primitive.INT32 -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return __gobind_out3[1].toInt()")
            }

            Primitive.UINT32 -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return __gobind_out3[1].toInt().toUInt()")
            }

            Primitive.INT64 -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return __gobind_out3[1]")
            }

            Primitive.UINT64 -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return __gobind_out3[1].toULong()")
            }

            Primitive.FLOAT32 -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return Float.fromBits(__gobind_out3[1].toInt())")
            }

            Primitive.FLOAT64 -> {
                body.addStatement("%T.checkSyncError(__gobind_out3)", index.goRuntime)
                body.addStatement("return Double.fromBits(__gobind_out3[1])")
            }

            Primitive.STRING -> body.addStatement(
                "return %T.takeSyncBytes(__gobind_out3).toString(Charsets.UTF_8)",
                index.goRuntime,
            )

            Primitive.BYTES -> body.addStatement(
                "return %T.takeSyncBytes(__gobind_out3)",
                index.goRuntime,
            )

            Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED ->
                throw IllegalArgumentException("Unsupported primitive: $primitive")
        }
    }
}
