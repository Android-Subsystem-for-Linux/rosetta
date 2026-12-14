package com.github.rosetta.binder.ksp

import com.github.rosetta.binder.ksp.BinderContractModel.ArrayType
import com.github.rosetta.binder.ksp.BinderContractModel.BINDER_RPC_CLASS
import com.github.rosetta.binder.ksp.BinderContractModel.BinderServiceType
import com.github.rosetta.binder.ksp.BinderContractModel.ByteArrayType
import com.github.rosetta.binder.ksp.BinderContractModel.CodecType
import com.github.rosetta.binder.ksp.BinderContractModel.IBinderType
import com.github.rosetta.binder.ksp.BinderContractModel.ListType
import com.github.rosetta.binder.ksp.BinderContractModel.PARCELABLE_CLASS
import com.github.rosetta.binder.ksp.BinderContractModel.ParcelableType
import com.github.rosetta.binder.ksp.BinderContractModel.PrimitiveKind
import com.github.rosetta.binder.ksp.BinderContractModel.PrimitiveType
import com.github.rosetta.binder.ksp.BinderContractModel.StringType
import com.github.rosetta.binder.ksp.BinderContractModel.UnitType
import com.squareup.kotlinpoet.CodeBlock

internal object BinderParcelCodecGen {
    fun emitWrite(
        parcel: String,
        value: String,
        type: CodecType,
        isReturnValue: Boolean,
        depth: Int = 0,
    ): CodeBlock = when (type) {
        UnitType -> CodeBlock.of("")

        is PrimitiveType -> emitWritePrimitive(parcel, value, type)

        is StringType -> CodeBlock.of("%L.writeString(%L)\n", parcel, value)

        is ByteArrayType -> CodeBlock.of("%L.writeByteArray(%L)\n", parcel, value)

        is IBinderType -> CodeBlock.of("%L.writeStrongBinder(%L)\n", parcel, value)

        is ParcelableType -> emitWriteParcelable(parcel, value, type, isReturnValue)

        is BinderServiceType -> emitWriteService(parcel, value, type)

        is ListType -> emitWriteCollection(
            parcel,
            value,
            type.element,
            type.nullable,
            isReturnValue,
            depth,
        )

        is ArrayType -> emitWriteCollection(
            parcel,
            value,
            type.element,
            type.nullable,
            isReturnValue,
            depth,
        )
    }

    fun emitRead(parcel: String, type: CodecType, depth: Int = 0): CodeBlock = when (type) {
        UnitType -> CodeBlock.of("Unit")

        is PrimitiveType -> emitReadPrimitive(parcel, type)

        is StringType -> if (type.nullable) {
            CodeBlock.of("%L.readString()", parcel)
        } else {
            CodeBlock.of(
                "requireNotNull(%L.readString()) { %S }",
                parcel,
                "Missing non-null String",
            )
        }

        is ByteArrayType -> if (type.nullable) {
            CodeBlock.of("%L.createByteArray()", parcel)
        } else {
            CodeBlock.of(
                "requireNotNull(%L.createByteArray()) { %S }",
                parcel,
                "Missing non-null ByteArray",
            )
        }

        is IBinderType -> if (type.nullable) {
            CodeBlock.of("%L.readStrongBinder()", parcel)
        } else {
            CodeBlock.of(
                "requireNotNull(%L.readStrongBinder()) { %S }",
                parcel,
                "Missing non-null IBinder",
            )
        }

        is ParcelableType -> emitReadParcelable(parcel, type)

        is BinderServiceType -> if (type.nullable) {
            CodeBlock.of(
                "%L.readStrongBinder()?.let { %T.asClient(it) }",
                parcel,
                type.binderClassName,
            )
        } else {
            CodeBlock.of(
                "%T.asClient(requireNotNull(%L.readStrongBinder()) { %S })",
                type.binderClassName,
                parcel,
                "Missing IBinder for ${type.className.simpleName}",
            )
        }

        is ListType -> emitReadList(parcel, type, depth)

        is ArrayType -> emitReadArray(parcel, type, depth)
    }

    private fun emitWritePrimitive(parcel: String, value: String, type: PrimitiveType): CodeBlock {
        if (type.nullable) {
            val inner = emitWriteNonNullPrimitive(parcel, "it", type.kind)
            return CodeBlock.builder()
                .beginControlFlow("if (%L == null)", value)
                .addStatement("%L.writeInt(0)", parcel)
                .nextControlFlow("else")
                .addStatement("%L.writeInt(1)", parcel)
                .addStatement("%L.let { %L }", value, inner)
                .endControlFlow()
                .build()
        }
        return CodeBlock.of("%L\n", emitWriteNonNullPrimitive(parcel, value, type.kind))
    }

    private fun emitWriteNonNullPrimitive(
        parcel: String,
        value: String,
        kind: PrimitiveKind,
    ): CodeBlock = when (kind) {
        PrimitiveKind.BOOLEAN -> CodeBlock.of("%L.writeInt(if (%L) 1 else 0)", parcel, value)
        PrimitiveKind.BYTE -> CodeBlock.of("%L.writeByte(%L)", parcel, value)
        PrimitiveKind.INT -> CodeBlock.of("%L.writeInt(%L)", parcel, value)
        PrimitiveKind.LONG -> CodeBlock.of("%L.writeLong(%L)", parcel, value)
        PrimitiveKind.FLOAT -> CodeBlock.of("%L.writeFloat(%L)", parcel, value)
        PrimitiveKind.DOUBLE -> CodeBlock.of("%L.writeDouble(%L)", parcel, value)
    }

    private fun emitReadPrimitive(parcel: String, type: PrimitiveType): CodeBlock {
        val raw = when (type.kind) {
            PrimitiveKind.BOOLEAN -> CodeBlock.of("(%L.readInt() != 0)", parcel)
            PrimitiveKind.BYTE -> CodeBlock.of("%L.readByte()", parcel)
            PrimitiveKind.INT -> CodeBlock.of("%L.readInt()", parcel)
            PrimitiveKind.LONG -> CodeBlock.of("%L.readLong()", parcel)
            PrimitiveKind.FLOAT -> CodeBlock.of("%L.readFloat()", parcel)
            PrimitiveKind.DOUBLE -> CodeBlock.of("%L.readDouble()", parcel)
        }
        return if (type.nullable) {
            CodeBlock.of("if (%L.readInt() == 0) null else %L", parcel, raw)
        } else {
            raw
        }
    }

    private fun emitWriteParcelable(
        parcel: String,
        value: String,
        type: ParcelableType,
        isReturnValue: Boolean,
    ): CodeBlock {
        val flag = if (isReturnValue) {
            CodeBlock.of("%T.PARCELABLE_WRITE_RETURN_VALUE", PARCELABLE_CLASS)
        } else {
            CodeBlock.of("0")
        }
        return when {
            type.polymorphic -> CodeBlock.of(
                "%T.writePolymorphic(%L, %L, %L)\n",
                BINDER_RPC_CLASS,
                parcel,
                value,
                flag,
            )

            type.nullable -> CodeBlock.of(
                "%T.writeTyped(%L, %L, %L)\n",
                BINDER_RPC_CLASS,
                parcel,
                value,
                flag,
            )

            else -> CodeBlock.of(
                "%T.writeTypedNonNull(%L, %L, %L)\n",
                BINDER_RPC_CLASS,
                parcel,
                value,
                flag,
            )
        }
    }

    private fun emitReadParcelable(parcel: String, type: ParcelableType): CodeBlock = when {
        type.polymorphic && type.nullable -> CodeBlock.of(
            "%T.readPolymorphic(%L, %T::class.java)",
            BINDER_RPC_CLASS,
            parcel,
            type.className,
        )

        type.polymorphic -> CodeBlock.of(
            "requireNotNull(%T.readPolymorphic(%L, %T::class.java)) { %S }",
            BINDER_RPC_CLASS,
            parcel,
            type.className,
            "Missing ${type.className.simpleName}",
        )

        type.nullable -> CodeBlock.of(
            "%T.readTyped(%L, %T::class.java)",
            BINDER_RPC_CLASS,
            parcel,
            type.className,
        )

        else -> CodeBlock.of(
            "%T.readTypedNonNull(%L, %T::class.java)",
            BINDER_RPC_CLASS,
            parcel,
            type.className,
        )
    }

    private fun emitWriteService(
        parcel: String,
        value: String,
        type: BinderServiceType,
    ): CodeBlock {
        val toBinderExpr = if (type.hasSuspend) {
            CodeBlock.of("%T.binderOf(it)", BINDER_RPC_CLASS)
        } else {
            CodeBlock.of(
                "%T.binderOrNull(it) ?: %T.asBinder(it)",
                BINDER_RPC_CLASS,
                type.binderClassName,
            )
        }
        return if (type.nullable) {
            CodeBlock.of("%L.writeStrongBinder(%L?.let { %L })\n", parcel, value, toBinderExpr)
        } else {
            CodeBlock.of("%L.writeStrongBinder(%L.let { %L })\n", parcel, value, toBinderExpr)
        }
    }

    private fun emitWriteCollection(
        parcel: String,
        value: String,
        element: CodecType,
        nullable: Boolean,
        isReturnValue: Boolean,
        depth: Int,
    ): CodeBlock {
        val itemVar = "__item$depth"
        val body = emitWrite(parcel, itemVar, element, isReturnValue, depth + 1)
        val builder = CodeBlock.builder()
        if (nullable) {
            builder.beginControlFlow("if (%L == null)", value)
            builder.addStatement("%L.writeInt(-1)", parcel)
            builder.nextControlFlow("else")
            builder.addStatement("%L.writeInt(%L.size)", parcel, value)
            builder.beginControlFlow("for (%L in %L)", itemVar, value)
            builder.add(body)
            builder.endControlFlow()
            builder.endControlFlow()
        } else {
            builder.addStatement("%L.writeInt(%L.size)", parcel, value)
            builder.beginControlFlow("for (%L in %L)", itemVar, value)
            builder.add(body)
            builder.endControlFlow()
        }
        return builder.build()
    }

    private fun emitReadList(parcel: String, type: ListType, depth: Int): CodeBlock {
        val sizeVar = "__size$depth"
        val elemRead = emitRead(parcel, type.element, depth + 1)
        return if (type.nullable) {
            CodeBlock.builder()
                .beginControlFlow("run")
                .addStatement("val %L = %L.readInt()", sizeVar, parcel)
                .addStatement("if (%L < 0) null else List(%L) { %L }", sizeVar, sizeVar, elemRead)
                .endControlFlow()
                .build()
        } else {
            CodeBlock.of("List(%L.readInt()) { %L }", parcel, elemRead)
        }
    }

    private fun emitReadArray(parcel: String, type: ArrayType, depth: Int): CodeBlock {
        val sizeVar = "__size$depth"
        val elemRead = emitRead(parcel, type.element, depth + 1)
        return if (type.nullable) {
            CodeBlock.builder()
                .beginControlFlow("run")
                .addStatement("val %L = %L.readInt()", sizeVar, parcel)
                .addStatement("if (%L < 0) null else Array(%L) { %L }", sizeVar, sizeVar, elemRead)
                .endControlFlow()
                .build()
        } else {
            CodeBlock.of("Array(%L.readInt()) { %L }", parcel, elemRead)
        }
    }
}
