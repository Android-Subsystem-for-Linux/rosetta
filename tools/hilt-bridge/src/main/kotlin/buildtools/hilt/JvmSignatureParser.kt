package buildtools.hilt

import com.squareup.javapoet.AnnotationSpec
import com.squareup.javapoet.ArrayTypeName
import com.squareup.javapoet.ClassName
import com.squareup.javapoet.CodeBlock
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.TypeVariableName
import com.squareup.javapoet.WildcardTypeName
import org.objectweb.asm.AnnotationVisitor
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.objectweb.asm.signature.SignatureReader
import org.objectweb.asm.signature.SignatureVisitor

/**
 * Converts JVM generic method signatures, ASM [Type] descriptors, and ASM annotation trees into
 * JavaPoet [TypeName] and [AnnotationSpec] values, plus deterministic canonical keys for
 * duplicate-binding detection.
 */
object JvmSignatureParser {
    data class EnumConst(val enumDescriptor: String, val constName: String)

    data class AnnotationData(val descriptor: String, val values: Map<String, Any?>) {
        fun toAnnotationSpec(classpath: ClasspathIndex): AnnotationSpec {
            val internal = descriptor.substring(1, descriptor.length - 1)
            val builder = AnnotationSpec.builder(classpath.resolveClassName(internal))
            for ((memberName, value) in values) {
                builder.addMember(memberName, formatValue(value, classpath))
            }
            return builder.build()
        }

        fun canonicalKey(classpath: ClasspathIndex): String {
            val internal = descriptor.substring(1, descriptor.length - 1)
            val className = classpath.resolveClassName(internal).canonicalName()
            if (values.isEmpty()) return "@$className"
            val sorted = values.entries
                .sortedBy { it.key }
                .joinToString(",") { (k, v) -> "$k=${canonicalValue(v, classpath)}" }
            return "@$className($sorted)"
        }
    }

    fun parseMethodReturnType(
        descriptor: String,
        signature: String?,
        classpath: ClasspathIndex,
    ): TypeName {
        if (signature == null) {
            return asmTypeToTypeName(Type.getReturnType(descriptor), classpath)
        }
        var parsed: TypeName? = null
        SignatureReader(signature).accept(
            object : SignatureVisitor(Opcodes.ASM9) {
                override fun visitReturnType(): SignatureVisitor =
                    TypeSignatureCollector(classpath) { parsed = it }
            },
        )
        return requireNotNull(parsed) {
            "Failed to parse generic return type from JVM signature '$signature'"
        }
    }

    fun asmTypeToTypeName(type: Type, classpath: ClasspathIndex): TypeName = when (type.sort) {
        Type.VOID -> TypeName.VOID
        Type.BOOLEAN -> TypeName.BOOLEAN
        Type.BYTE -> TypeName.BYTE
        Type.CHAR -> TypeName.CHAR
        Type.SHORT -> TypeName.SHORT
        Type.INT -> TypeName.INT
        Type.LONG -> TypeName.LONG
        Type.FLOAT -> TypeName.FLOAT
        Type.DOUBLE -> TypeName.DOUBLE
        Type.ARRAY -> ArrayTypeName.of(asmTypeToTypeName(type.elementType, classpath))
        Type.OBJECT -> classpath.resolveClassName(type.internalName)
        else -> error("Unsupported ASM type sort ${type.sort} for '$type'")
    }

    fun collectAnnotation(
        descriptor: String,
        onComplete: (AnnotationData) -> Unit,
    ): AnnotationVisitor {
        val values = LinkedHashMap<String, Any?>()
        return object : AnnotationVisitor(Opcodes.ASM9) {
            override fun visit(name: String, value: Any?) {
                values[name] = normalizePrimitiveArray(value)
            }

            override fun visitEnum(name: String, enumDesc: String, value: String) {
                values[name] = EnumConst(enumDesc, value)
            }

            override fun visitAnnotation(name: String, nestedDesc: String): AnnotationVisitor =
                collectAnnotation(nestedDesc) { nested -> values[name] = nested }

            override fun visitArray(name: String): AnnotationVisitor {
                val items = mutableListOf<Any?>()
                return object : AnnotationVisitor(Opcodes.ASM9) {
                    override fun visit(elemName: String?, value: Any?) {
                        items += value
                    }

                    override fun visitEnum(elemName: String?, enumDesc: String, value: String) {
                        items += EnumConst(enumDesc, value)
                    }

                    override fun visitAnnotation(
                        elemName: String?,
                        nestedDesc: String,
                    ): AnnotationVisitor = collectAnnotation(nestedDesc) { items += it }

                    override fun visitEnd() {
                        values[name] = items.toList()
                    }
                }
            }

            override fun visitEnd() {
                onComplete(AnnotationData(descriptor, values))
            }
        }
    }

    private fun normalizePrimitiveArray(value: Any?): Any? = when (value) {
        is BooleanArray -> value.toList()
        is ByteArray -> value.toList()
        is ShortArray -> value.toList()
        is CharArray -> value.toList()
        is IntArray -> value.toList()
        is LongArray -> value.toList()
        is FloatArray -> value.toList()
        is DoubleArray -> value.toList()
        else -> value
    }

    private fun formatValue(value: Any?, classpath: ClasspathIndex): CodeBlock = when (value) {
        is String -> CodeBlock.of("\$S", value)

        is Boolean, is Int, is Short, is Byte -> CodeBlock.of("\$L", value)

        is Long -> CodeBlock.of("\$LL", value)

        is Float -> CodeBlock.of("\$LF", value)

        is Double -> CodeBlock.of("\$LD", value)

        is Char -> CodeBlock.of("'\$L'", escapeChar(value))

        is Type -> CodeBlock.of("\$T.class", asmTypeToTypeName(value, classpath))

        is EnumConst -> {
            val internal = value.enumDescriptor.substring(1, value.enumDescriptor.length - 1)
            CodeBlock.of("\$T.\$L", classpath.resolveClassName(internal), value.constName)
        }

        is AnnotationData -> CodeBlock.of("\$L", value.toAnnotationSpec(classpath))

        is List<*> -> {
            val formatted = value.map { formatValue(it, classpath) }
            CodeBlock.builder()
                .add("{")
                .add(CodeBlock.join(formatted, ", "))
                .add("}")
                .build()
        }

        else -> error("Unsupported annotation member value: $value")
    }

    private fun canonicalValue(value: Any?, classpath: ClasspathIndex): String = when (value) {
        is String -> "\"$value\""

        is Type -> "${asmTypeToTypeName(value, classpath)}.class"

        is EnumConst -> {
            val internal = value.enumDescriptor.substring(1, value.enumDescriptor.length - 1)
            "${classpath.resolveClassName(internal).canonicalName()}.${value.constName}"
        }

        is AnnotationData -> value.canonicalKey(classpath)

        is List<*> -> value.joinToString(",", "[", "]") { canonicalValue(it, classpath) }

        else -> value.toString()
    }

    private fun escapeChar(ch: Char): String = when (ch) {
        '\\' -> "\\\\"
        '\'' -> "\\'"
        '\n' -> "\\n"
        '\r' -> "\\r"
        '\t' -> "\\t"
        else -> ch.toString()
    }

    private class TypeSignatureCollector(
        private val classpath: ClasspathIndex,
        private val onFinish: (TypeName) -> Unit,
    ) : SignatureVisitor(Opcodes.ASM9) {
        private var outerParameterized: ParameterizedTypeName? = null
        private var currentClass: ClassName? = null
        private var currentInnerName: String? = null
        private val currentArgs = mutableListOf<TypeName>()

        override fun visitBaseType(descriptor: Char) {
            val primitive = when (descriptor) {
                'V' -> TypeName.VOID
                'Z' -> TypeName.BOOLEAN
                'B' -> TypeName.BYTE
                'C' -> TypeName.CHAR
                'S' -> TypeName.SHORT
                'I' -> TypeName.INT
                'J' -> TypeName.LONG
                'F' -> TypeName.FLOAT
                'D' -> TypeName.DOUBLE
                else -> error("Unknown JVM primitive descriptor '$descriptor'")
            }
            onFinish(primitive)
        }

        override fun visitTypeVariable(name: String) {
            onFinish(TypeVariableName.get(name))
        }

        override fun visitArrayType(): SignatureVisitor =
            TypeSignatureCollector(classpath) { elem -> onFinish(ArrayTypeName.of(elem)) }

        override fun visitClassType(name: String) {
            outerParameterized = null
            currentClass = classpath.resolveClassName(name)
            currentInnerName = null
            currentArgs.clear()
        }

        override fun visitInnerClassType(name: String) {
            when (val outer = finalizeCurrent()) {
                is ParameterizedTypeName -> {
                    outerParameterized = outer
                    currentClass = null
                    currentInnerName = name
                }

                is ClassName -> {
                    outerParameterized = null
                    currentClass = outer.nestedClass(name)
                    currentInnerName = null
                }

                else -> error("Unexpected outer type '$outer' for inner class '$name'")
            }
            currentArgs.clear()
        }

        override fun visitTypeArgument() {
            currentArgs += WildcardTypeName.subtypeOf(TypeName.OBJECT)
        }

        override fun visitTypeArgument(wildcard: Char): SignatureVisitor =
            TypeSignatureCollector(classpath) { arg ->
                currentArgs += when (wildcard) {
                    INSTANCEOF -> arg
                    EXTENDS -> WildcardTypeName.subtypeOf(arg)
                    SUPER -> WildcardTypeName.supertypeOf(arg)
                    else -> error("Unknown JVM type-argument wildcard '$wildcard'")
                }
            }

        override fun visitEnd() {
            onFinish(finalizeCurrent())
        }

        private fun finalizeCurrent(): TypeName {
            val outer = outerParameterized
            if (outer != null) {
                val inner = requireNotNull(currentInnerName) { "Missing inner class name" }
                return outer.nestedClass(inner, currentArgs.toList())
            }
            val base = requireNotNull(currentClass) { "Missing class type before visitEnd()" }
            return if (currentArgs.isEmpty()) {
                base
            } else {
                ParameterizedTypeName.get(base, *currentArgs.toTypedArray())
            }
        }
    }
}
