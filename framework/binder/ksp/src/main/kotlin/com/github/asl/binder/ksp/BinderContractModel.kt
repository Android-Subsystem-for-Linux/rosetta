package com.github.asl.binder.ksp

import com.google.devtools.ksp.symbol.KSFile
import com.squareup.kotlinpoet.BOOLEAN
import com.squareup.kotlinpoet.BYTE
import com.squareup.kotlinpoet.BYTE_ARRAY
import com.squareup.kotlinpoet.ClassName
import com.squareup.kotlinpoet.DOUBLE
import com.squareup.kotlinpoet.FLOAT
import com.squareup.kotlinpoet.INT
import com.squareup.kotlinpoet.LIST
import com.squareup.kotlinpoet.LONG
import com.squareup.kotlinpoet.ParameterizedTypeName.Companion.parameterizedBy
import com.squareup.kotlinpoet.STRING
import com.squareup.kotlinpoet.TypeName
import com.squareup.kotlinpoet.UNIT

internal object BinderContractModel {
    enum class MethodKind {
        SUSPEND,
        SYNC,
        ONEWAY,
    }

    enum class PrimitiveKind(val typeName: TypeName) {
        BOOLEAN(com.squareup.kotlinpoet.BOOLEAN),
        BYTE(com.squareup.kotlinpoet.BYTE),
        INT(com.squareup.kotlinpoet.INT),
        LONG(com.squareup.kotlinpoet.LONG),
        FLOAT(com.squareup.kotlinpoet.FLOAT),
        DOUBLE(com.squareup.kotlinpoet.DOUBLE),
    }

    sealed interface CodecType {
        fun toTypeName(): TypeName
    }

    data object UnitType : CodecType {
        override fun toTypeName(): TypeName = UNIT
    }

    data class PrimitiveType(val kind: PrimitiveKind, val nullable: Boolean) : CodecType {
        override fun toTypeName(): TypeName = kind.typeName.copy(nullable = nullable)
    }

    data class StringType(val nullable: Boolean) : CodecType {
        override fun toTypeName(): TypeName = STRING.copy(nullable = nullable)
    }

    data class ByteArrayType(val nullable: Boolean) : CodecType {
        override fun toTypeName(): TypeName = BYTE_ARRAY.copy(nullable = nullable)
    }

    data class IBinderType(val nullable: Boolean) : CodecType {
        override fun toTypeName(): TypeName = IBINDER_CLASS.copy(nullable = nullable)
    }

    data class ParcelableType(
        val className: ClassName,
        val nullable: Boolean,
        val polymorphic: Boolean,
    ) : CodecType {
        override fun toTypeName(): TypeName = className.copy(nullable = nullable)
    }

    data class BinderServiceType(
        val className: ClassName,
        val binderClassName: ClassName,
        val hasSuspend: Boolean,
        val nullable: Boolean,
    ) : CodecType {
        override fun toTypeName(): TypeName = className.copy(nullable = nullable)
    }

    data class ListType(val element: CodecType, val nullable: Boolean) : CodecType {
        override fun toTypeName(): TypeName =
            LIST.parameterizedBy(element.toTypeName()).copy(nullable = nullable)
    }

    data class ArrayType(val element: CodecType, val nullable: Boolean) : CodecType {
        override fun toTypeName(): TypeName =
            ARRAY_CLASS.parameterizedBy(element.toTypeName()).copy(nullable = nullable)
    }

    data class ParamSpec(val name: String, val type: CodecType)

    data class MethodSpec(
        val name: String,
        val txOffset: Int,
        val kind: MethodKind,
        val params: List<ParamSpec>,
        val returnType: CodecType,
    )

    data class ServiceSpec(
        val pkg: String,
        val simpleName: String,
        val descriptor: String,
        val className: ClassName,
        val binderClassName: ClassName,
        val isInternal: Boolean,
        val methods: List<MethodSpec>,
        val containingFile: KSFile?,
    ) {
        val hasSuspendMethods: Boolean = methods.any { it.kind == MethodKind.SUSPEND }
    }

    val IBINDER_CLASS = ClassName("android.os", "IBinder")
    val BINDER_CLASS = ClassName("android.os", "Binder")
    val PARCEL_CLASS = ClassName("android.os", "Parcel")
    val PARCELABLE_CLASS = ClassName("android.os", "Parcelable")
    val COROUTINE_SCOPE_CLASS = ClassName("kotlinx.coroutines", "CoroutineScope")
    val BINDER_RPC_CLASS = ClassName("com.github.asl.binder", "BinderRpc")
    val BINDER_RPC_CLIENT_CLASS = ClassName("com.github.asl.binder", "BinderRpcClient")
    val BINDER_RPC_STUB_CLASS = ClassName("com.github.asl.binder", "BinderRpcStub")
    val BINDER_SERVICE_DESCRIPTOR_CLASS =
        ClassName("com.github.asl.binder", "BinderServiceDescriptor")
    private val ARRAY_CLASS = ClassName("kotlin", "Array")
}
