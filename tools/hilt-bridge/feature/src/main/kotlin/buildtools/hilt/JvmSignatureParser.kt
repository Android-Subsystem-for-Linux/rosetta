package buildtools.hilt

import com.squareup.javapoet.AnnotationSpec
import com.squareup.javapoet.ArrayTypeName
import com.squareup.javapoet.ClassName
import com.squareup.javapoet.CodeBlock
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.WildcardTypeName
import java.util.Locale
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.objectweb.asm.signature.SignatureReader
import org.objectweb.asm.signature.SignatureVisitor
import org.objectweb.asm.tree.AnnotationNode

/**
 * Converts JVM generic signatures, ASM [Type] descriptors, and ASM [AnnotationNode]s into
 * JavaPoet [TypeName] and [AnnotationSpec] values, resolving inherited interface type parameters.
 */
object JvmSignatureParser {
    private val JAVA_FLOAT = ClassName.get("java.lang", "Float")
    private val JAVA_DOUBLE = ClassName.get("java.lang", "Double")

    fun parseMethodReturnType(
        descriptor: String,
        signature: String?,
        classpath: ClasspathIndex,
        typeEnv: Map<String, TypeName> = emptyMap(),
    ): TypeName {
        if (signature == null) {
            return asmTypeToTypeName(Type.getReturnType(descriptor), classpath)
        }
        var parsed: TypeName? = null
        SignatureReader(signature).accept(
            object : SignatureVisitor(Opcodes.ASM9) {
                override fun visitReturnType(): SignatureVisitor =
                    TypeSignatureCollector(classpath, typeEnv, signature) { parsed = it }
            },
        )
        return requireNotNull(parsed) {
            "Failed to parse generic return type from JVM signature '$signature'"
        }
    }

    fun parseFormalTypeParameters(classSignature: String?): List<String> {
        if (classSignature == null) return emptyList()
        val params = mutableListOf<String>()
        SignatureReader(classSignature).accept(
            object : SignatureVisitor(Opcodes.ASM9) {
                override fun visitFormalTypeParameter(name: String) {
                    params += name
                }
            },
        )
        return params
    }

    fun parseSuperInterfaceTypeArguments(
        classSignature: String?,
        classpath: ClasspathIndex,
        typeEnv: Map<String, TypeName>,
    ): Map<String, List<TypeName>> {
        if (classSignature == null) return emptyMap()
        val result = LinkedHashMap<String, List<TypeName>>()
        SignatureReader(classSignature).accept(
            object : SignatureVisitor(Opcodes.ASM9) {
                override fun visitInterface(): SignatureVisitor =
                    SuperInterfaceCollector(classpath, typeEnv, classSignature) { iface, args ->
                        result[iface] = args
                    }
            },
        )
        return result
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

    fun toAnnotationSpec(node: AnnotationNode, classpath: ClasspathIndex): AnnotationSpec {
        val internal = node.desc.substring(1, node.desc.length - 1)
        val builder = AnnotationSpec.builder(classpath.resolveClassName(internal))
        val raw = node.values.orEmpty()
        val members = (0 until raw.size step 2)
            .map { (raw[it] as String) to raw[it + 1] }
            .sortedBy { it.first }
        for ((name, value) in members) {
            builder.addMember(name, formatAnnotationValue(value, classpath))
        }
        return builder.build()
    }

    private fun formatAnnotationValue(value: Any?, classpath: ClasspathIndex): CodeBlock =
        when (value) {
            is String -> CodeBlock.of("\$S", value)
            is Boolean, is Int, is Short, is Byte -> CodeBlock.of("\$L", value)
            is Long -> CodeBlock.of("\$LL", value)
            is Float -> formatFloat(value)
            is Double -> formatDouble(value)
            is Char -> CodeBlock.of("'\$L'", escapeChar(value))
            is Type -> CodeBlock.of("\$T.class", asmTypeToTypeName(value, classpath))
            is Array<*> -> formatEnumValue(value, classpath)
            is AnnotationNode -> CodeBlock.of("\$L", toAnnotationSpec(value, classpath))
            is List<*> -> formatList(value, classpath)
            is BooleanArray -> formatList(value.toList(), classpath)
            is ByteArray -> formatList(value.toList(), classpath)
            is ShortArray -> formatList(value.toList(), classpath)
            is CharArray -> formatList(value.toList(), classpath)
            is IntArray -> formatList(value.toList(), classpath)
            is LongArray -> formatList(value.toList(), classpath)
            is FloatArray -> formatList(value.toList(), classpath)
            is DoubleArray -> formatList(value.toList(), classpath)
            else -> error("Unsupported ASM annotation member value: $value")
        }

    private fun formatFloat(value: Float): CodeBlock = when {
        value.isNaN() -> CodeBlock.of("\$T.NaN", JAVA_FLOAT)
        value == Float.POSITIVE_INFINITY -> CodeBlock.of("\$T.POSITIVE_INFINITY", JAVA_FLOAT)
        value == Float.NEGATIVE_INFINITY -> CodeBlock.of("\$T.NEGATIVE_INFINITY", JAVA_FLOAT)
        else -> CodeBlock.of("\$LF", value)
    }

    private fun formatDouble(value: Double): CodeBlock = when {
        value.isNaN() -> CodeBlock.of("\$T.NaN", JAVA_DOUBLE)
        value == Double.POSITIVE_INFINITY -> CodeBlock.of("\$T.POSITIVE_INFINITY", JAVA_DOUBLE)
        value == Double.NEGATIVE_INFINITY -> CodeBlock.of("\$T.NEGATIVE_INFINITY", JAVA_DOUBLE)
        else -> CodeBlock.of("\$LD", value)
    }

    private fun formatEnumValue(value: Array<*>, classpath: ClasspathIndex): CodeBlock {
        val enumDesc = requireNotNull(value[0]) as String
        val constName = requireNotNull(value[1]) as String
        val internal = enumDesc.substring(1, enumDesc.length - 1)
        return CodeBlock.of("\$T.\$L", classpath.resolveClassName(internal), constName)
    }

    private fun formatList(values: List<*>, classpath: ClasspathIndex): CodeBlock =
        CodeBlock.builder()
            .add("{")
            .add(CodeBlock.join(values.map { formatAnnotationValue(it, classpath) }, ", "))
            .add("}")
            .build()

    private fun escapeChar(ch: Char): String = when (ch) {
        '\\' -> "\\\\"

        '\'' -> "\\'"

        '\"' -> "\\\""

        '\n' -> "\\n"

        '\r' -> "\\r"

        '\t' -> "\\t"

        '\b' -> "\\b"

        '\u000C' -> "\\f"

        else -> if (ch.code < 0x20 || ch.code >= 0x7F) {
            String.format(Locale.ROOT, "\\u%04x", ch.code)
        } else {
            ch.toString()
        }
    }

    private class SuperInterfaceCollector(
        private val classpath: ClasspathIndex,
        private val typeEnv: Map<String, TypeName>,
        private val sourceSignature: String,
        private val onFinish: (String, List<TypeName>) -> Unit,
    ) : SignatureVisitor(Opcodes.ASM9) {
        private var internalName: String? = null
        private val args = mutableListOf<TypeName>()

        override fun visitClassType(name: String) {
            internalName = name
            args.clear()
        }

        override fun visitInnerClassType(name: String) {
            val outer = requireNotNull(internalName) {
                "Missing outer class for inner interface '$name' in '$sourceSignature'"
            }
            internalName = "$outer\$$name"
            args.clear()
        }

        override fun visitTypeArgument() {
            args += WildcardTypeName.subtypeOf(TypeName.OBJECT)
        }

        override fun visitTypeArgument(wildcard: Char): SignatureVisitor =
            TypeSignatureCollector(classpath, typeEnv, sourceSignature) { arg ->
                args += wrapWildcard(wildcard, arg)
            }

        override fun visitEnd() {
            val name = requireNotNull(internalName) {
                "Missing interface name before visitEnd() in '$sourceSignature'"
            }
            onFinish(name, args.toList())
        }
    }

    private class TypeSignatureCollector(
        private val classpath: ClasspathIndex,
        private val typeEnv: Map<String, TypeName>,
        private val sourceSignature: String,
        private val onFinish: (TypeName) -> Unit,
    ) : SignatureVisitor(Opcodes.ASM9) {
        private var outerParameterized: ParameterizedTypeName? = null
        private var currentClass: ClassName? = null
        private var currentInnerName: String? = null
        private val currentArgs = mutableListOf<TypeName>()

        override fun visitBaseType(descriptor: Char) {
            onFinish(asmTypeToTypeName(Type.getType(descriptor.toString()), classpath))
        }

        override fun visitTypeVariable(name: String) {
            val resolved = requireNotNull(typeEnv[name]) {
                "Unbound type variable '$name' in JVM signature '$sourceSignature'"
            }
            onFinish(resolved)
        }

        override fun visitArrayType(): SignatureVisitor =
            TypeSignatureCollector(classpath, typeEnv, sourceSignature) { elem ->
                onFinish(ArrayTypeName.of(elem))
            }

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
            TypeSignatureCollector(classpath, typeEnv, sourceSignature) { arg ->
                currentArgs += wrapWildcard(wildcard, arg)
            }

        override fun visitEnd() = onFinish(finalizeCurrent())

        private fun finalizeCurrent(): TypeName {
            outerParameterized?.let { outer ->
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

    private fun wrapWildcard(wildcard: Char, arg: TypeName): TypeName = when (wildcard) {
        SignatureVisitor.INSTANCEOF -> arg
        SignatureVisitor.EXTENDS -> WildcardTypeName.subtypeOf(arg)
        SignatureVisitor.SUPER -> WildcardTypeName.supertypeOf(arg)
        else -> error("Unknown JVM type-argument wildcard '$wildcard'")
    }
}
