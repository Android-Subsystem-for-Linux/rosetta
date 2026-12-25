package buildtools.gobind.codegen

import buildtools.gobind.codegen.KotlinEmitterHelpers.ModuleIndex
import buildtools.gobind.ir.Field
import buildtools.gobind.ir.Primitive
import buildtools.gobind.ir.Record
import buildtools.gobind.ir.TypeRef
import com.squareup.kotlinpoet.ANY
import com.squareup.kotlinpoet.BOOLEAN
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.FunSpec
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.KModifier

internal object WireCodecEmitter {
    fun containsByteArray(ref: TypeRef): Boolean = when (ref.kindCase) {
        TypeRef.KindCase.PRIMITIVE -> ref.primitive == Primitive.BYTES
        TypeRef.KindCase.SLICE -> containsByteArray(ref.slice)
        else -> false
    }

    fun encodedSizeExpr(
        valueCode: CodeBlock,
        ref: TypeRef,
        index: ModuleIndex,
        depth: Int = 0,
    ): CodeBlock = when (ref.kindCase) {
        TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
            Primitive.BOOL -> CodeBlock.of("1")

            Primitive.INT32, Primitive.UINT32, Primitive.FLOAT32 -> CodeBlock.of("4")

            Primitive.INT64, Primitive.UINT64, Primitive.FLOAT64 -> CodeBlock.of("8")

            Primitive.STRING -> CodeBlock.of(
                "4 + %T.utf8Length(%L)",
                index.goBufferWriter,
                valueCode,
            )

            Primitive.BYTES -> CodeBlock.of("4 + (%L).size", valueCode)

            Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED, null ->
                throw IllegalArgumentException("Unsupported primitive: ${ref.primitive}")
        }

        TypeRef.KindCase.RECORD -> CodeBlock.of("(%L).encodedSize()", valueCode)

        TypeRef.KindCase.SLICE -> {
            val elemVar = "__gobind_el$depth"
            val elemSize = encodedSizeExpr(
                CodeBlock.of("%N", elemVar),
                ref.slice,
                index,
                depth + 1,
            )
            val fixed = elemSize.toString().toIntOrNull()
            if (fixed != null) {
                CodeBlock.of("4 + (%L).size * %L", valueCode, fixed)
            } else {
                CodeBlock.of("4 + (%L).sumOf { %N -> %L }", valueCode, elemVar, elemSize)
            }
        }

        TypeRef.KindCase.HANDLE, TypeRef.KindCase.IFACE -> CodeBlock.of("8")

        TypeRef.KindCase.KIND_NOT_SET, null ->
            throw IllegalArgumentException("Unset TypeRef kind")
    }

    fun sumEncodedSizeExpr(terms: List<CodeBlock>): CodeBlock {
        if (terms.isEmpty()) {
            return CodeBlock.of("0")
        }
        var constSum = 0
        val dynamicTerms = ArrayList<CodeBlock>()
        for (term in terms) {
            val literal = term.toString().toIntOrNull()
            if (literal != null) {
                constSum += literal
            } else {
                dynamicTerms += term
            }
        }
        if (dynamicTerms.isEmpty()) {
            return CodeBlock.of("%L", constSum)
        }
        val allTerms = ArrayList<CodeBlock>(dynamicTerms.size + if (constSum != 0) 1 else 0)
        if (constSum != 0) {
            allTerms += CodeBlock.of("%L", constSum)
        }
        allTerms += dynamicTerms
        val out = CodeBlock.builder()
        for ((i, term) in allTerms.withIndex()) {
            if (i > 0) {
                out.add(" + ")
            }
            out.add("%L", term)
        }
        return out.build()
    }

    fun encodeBufferValue(
        writerName: String,
        valueCode: CodeBlock,
        ref: TypeRef,
        depth: Int = 0,
    ): CodeBlock = when (ref.kindCase) {
        TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
            Primitive.BOOL -> CodeBlock.of("%N.writeBool(%L)\n", writerName, valueCode)

            Primitive.INT32 -> CodeBlock.of("%N.writeInt32(%L)\n", writerName, valueCode)

            Primitive.UINT32 -> CodeBlock.of(
                "%N.writeInt32((%L).toInt())\n",
                writerName,
                valueCode,
            )

            Primitive.INT64 -> CodeBlock.of("%N.writeInt64(%L)\n", writerName, valueCode)

            Primitive.UINT64 -> CodeBlock.of(
                "%N.writeInt64((%L).toLong())\n",
                writerName,
                valueCode,
            )

            Primitive.FLOAT32 -> CodeBlock.of("%N.writeFloat32(%L)\n", writerName, valueCode)

            Primitive.FLOAT64 -> CodeBlock.of("%N.writeFloat64(%L)\n", writerName, valueCode)

            Primitive.STRING -> CodeBlock.of("%N.writeString(%L)\n", writerName, valueCode)

            Primitive.BYTES -> CodeBlock.of("%N.writeBytes(%L)\n", writerName, valueCode)

            Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED, null ->
                throw IllegalArgumentException("Unsupported primitive: ${ref.primitive}")
        }

        TypeRef.KindCase.RECORD -> CodeBlock.of("(%L).encodeTo(%N)\n", valueCode, writerName)

        TypeRef.KindCase.SLICE -> {
            val elemVar = "__gobind_el$depth"
            CodeBlock.builder()
                .addStatement("%N.writeInt32((%L).size)", writerName, valueCode)
                .beginControlFlow("for (%N in %L)", elemVar, valueCode)
                .add(
                    encodeBufferValue(
                        writerName,
                        CodeBlock.of("%N", elemVar),
                        ref.slice,
                        depth + 1,
                    ),
                )
                .endControlFlow()
                .build()
        }

        TypeRef.KindCase.HANDLE,
        TypeRef.KindCase.IFACE,
        TypeRef.KindCase.KIND_NOT_SET,
        null,
        -> throw IllegalArgumentException("Not a wire buffer kind: ${ref.kindCase}")
    }

    fun decodeBufferExpr(readerExpr: CodeBlock, ref: TypeRef, index: ModuleIndex): CodeBlock =
        when (ref.kindCase) {
            TypeRef.KindCase.PRIMITIVE -> when (ref.primitive) {
                Primitive.BOOL -> CodeBlock.of("%L.readBool()", readerExpr)

                Primitive.INT32 -> CodeBlock.of("%L.readInt32()", readerExpr)

                Primitive.UINT32 -> CodeBlock.of("%L.readInt32().toUInt()", readerExpr)

                Primitive.INT64 -> CodeBlock.of("%L.readInt64()", readerExpr)

                Primitive.UINT64 -> CodeBlock.of("%L.readInt64().toULong()", readerExpr)

                Primitive.FLOAT32 -> CodeBlock.of("%L.readFloat32()", readerExpr)

                Primitive.FLOAT64 -> CodeBlock.of("%L.readFloat64()", readerExpr)

                Primitive.STRING -> CodeBlock.of("%L.readString()", readerExpr)

                Primitive.BYTES -> CodeBlock.of("%L.readBytes()", readerExpr)

                Primitive.PRIMITIVE_UNSPECIFIED, Primitive.UNRECOGNIZED, null ->
                    throw IllegalArgumentException("Unsupported primitive: ${ref.primitive}")
            }

            TypeRef.KindCase.RECORD -> CodeBlock.of(
                "%T.decodeFrom(%L)",
                index.record(ref.record).className,
                readerExpr,
            )

            TypeRef.KindCase.SLICE -> CodeBlock.of(
                "%L.readSlice { %L }",
                readerExpr,
                decodeBufferExpr(readerExpr, ref.slice, index),
            )

            TypeRef.KindCase.HANDLE -> CodeBlock.of(
                "%T(%T.requireHandle(%L.readInt64()))",
                index.handle(ref.handle).className,
                index.goRuntime,
                readerExpr,
            )

            TypeRef.KindCase.IFACE -> CodeBlock.of(
                "%T(%T.requireHandle(%L.readInt64()))",
                index.iface(ref.iface).proxyClassName,
                index.goRuntime,
                readerExpr,
            )

            TypeRef.KindCase.KIND_NOT_SET, null ->
                throw IllegalArgumentException("Unset TypeRef kind")
        }

    fun buildRecordEquals(rec: Record, className: ClassName): FunSpec {
        val body = CodeBlock.builder()
            .addStatement("if (this === other) return true")
            .addStatement("if (other !is %T) return false", className)
        for (field in rec.fieldsList) {
            val lhs = CodeBlock.of("this.%N", field.kotlinName)
            val rhs = CodeBlock.of("other.%N", field.kotlinName)
            if (containsByteArray(field.type)) {
                body.addStatement("if (!(%L)) return false", valueEqualsExpr(lhs, rhs, field.type))
            } else {
                body.addStatement("if (%L != %L) return false", lhs, rhs)
            }
        }
        body.addStatement("return true")
        return FunSpec.builder("equals")
            .addModifiers(KModifier.OVERRIDE)
            .addParameter("other", ANY.copy(nullable = true))
            .returns(BOOLEAN)
            .addCode(body.build())
            .build()
    }

    fun buildRecordHashCode(rec: Record): FunSpec {
        val fields = rec.fieldsList
        val body = CodeBlock.builder()

        fun hashExpr(field: Field): CodeBlock =
            valueHashExpr(CodeBlock.of("this.%N", field.kotlinName), field.type)
        if (fields.size == 1) {
            body.addStatement("return %L", hashExpr(fields[0]))
        } else {
            body.addStatement("var __gobind_hash = %L", hashExpr(fields[0]))
            for (i in 1 until fields.size) {
                body.addStatement("__gobind_hash = 31 * __gobind_hash + %L", hashExpr(fields[i]))
            }
            body.addStatement("return __gobind_hash")
        }
        return FunSpec.builder("hashCode")
            .addModifiers(KModifier.OVERRIDE)
            .returns(INT)
            .addCode(body.build())
            .build()
    }

    private fun valueEqualsExpr(
        lhs: CodeBlock,
        rhs: CodeBlock,
        ref: TypeRef,
        depth: Int = 0,
    ): CodeBlock = when {
        ref.kindCase == TypeRef.KindCase.PRIMITIVE && ref.primitive == Primitive.BYTES ->
            CodeBlock.of("%L.contentEquals(%L)", lhs, rhs)

        ref.kindCase == TypeRef.KindCase.SLICE && containsByteArray(ref.slice) -> {
            val idx = "__gobind_i$depth"
            val inner = valueEqualsExpr(
                CodeBlock.of("%L[%N]", lhs, idx),
                CodeBlock.of("%L[%N]", rhs, idx),
                ref.slice,
                depth + 1,
            )
            CodeBlock.of(
                "%L.size == %L.size && %L.indices.all { %N -> %L }",
                lhs,
                rhs,
                lhs,
                idx,
                inner,
            )
        }

        else -> CodeBlock.of("%L == %L", lhs, rhs)
    }

    private fun valueHashExpr(value: CodeBlock, ref: TypeRef, depth: Int = 0): CodeBlock = when {
        ref.kindCase == TypeRef.KindCase.PRIMITIVE && ref.primitive == Primitive.BYTES ->
            CodeBlock.of("%L.contentHashCode()", value)

        ref.kindCase == TypeRef.KindCase.SLICE && containsByteArray(ref.slice) -> {
            val acc = "__gobind_acc$depth"
            val el = "__gobind_el$depth"
            val inner = valueHashExpr(CodeBlock.of("%N", el), ref.slice, depth + 1)
            CodeBlock.of(
                "%L.fold(1) { %N, %N -> 31 * %N + %L }",
                value,
                acc,
                el,
                acc,
                inner,
            )
        }

        else -> CodeBlock.of("%L.hashCode()", value)
    }
}
