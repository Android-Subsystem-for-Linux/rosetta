package com.github.rosetta.startup.ksp

import com.github.rosetta.startup.FailurePolicy
import com.github.rosetta.startup.Processes
import com.github.rosetta.startup.Task
import com.github.rosetta.startup.Trigger
import com.github.rosetta.startup.Triggers
import com.google.devtools.ksp.processing.KSPLogger
import com.google.devtools.ksp.symbol.ClassKind
import com.google.devtools.ksp.symbol.KSAnnotation
import com.google.devtools.ksp.symbol.KSClassDeclaration
import com.google.devtools.ksp.symbol.KSDeclaration
import com.google.devtools.ksp.symbol.KSFunctionDeclaration
import com.google.devtools.ksp.symbol.KSType
import com.google.devtools.ksp.symbol.KSTypeReference
import com.google.devtools.ksp.symbol.KSValueParameter
import com.google.devtools.ksp.symbol.Modifier
import com.google.devtools.ksp.symbol.Variance
import com.squareup.kotlinpoet.AnnotationSpec
import com.squareup.kotlinpoet.CodeBlock
import com.squareup.kotlinpoet.ParameterizedTypeName
import com.squareup.kotlinpoet.ParameterizedTypeName.Companion.parameterizedBy
import com.squareup.kotlinpoet.STAR
import com.squareup.kotlinpoet.TypeName
import com.squareup.kotlinpoet.WildcardTypeName
import com.squareup.kotlinpoet.buildCodeBlock
import com.squareup.kotlinpoet.ksp.toClassName
import com.squareup.kotlinpoet.ksp.toTypeName

/** Validates `@Task`/`@Trigger` KSP symbols and extracts typed [TaskModel] descriptors. */
internal class TaskModelExtractor(private val logger: KSPLogger) {
    fun extract(function: KSFunctionDeclaration): TaskModel? {
        val callTarget = resolveCallTarget(function) ?: return null
        val taskAnnotation = function.annotations.firstOrNull { it.isAnnotation(TASK_ANNOTATION) }
            ?: return null

        val taskName = (taskAnnotation.findArg("name") as? String)?.trim()
        if (taskName.isNullOrEmpty()) {
            logger.error("@Task annotation must specify a non-blank 'name'", symbol = function)
            return null
        }

        val failurePolicyName = extractEnumEntryName(taskAnnotation.findArg("failurePolicy"))
            ?: FailurePolicy.FAIL_FAST.name
        val failurePolicy = runCatching { FailurePolicy.valueOf(failurePolicyName) }
            .getOrDefault(FailurePolicy.FAIL_FAST)

        val timeoutMs = (taskAnnotation.findArg("timeoutMs") as? Number)?.toLong() ?: 0L
        if (timeoutMs < 0L) {
            logger.error(
                "@Task '$taskName' has invalid timeoutMs=$timeoutMs (must be >= 0)",
                symbol = function,
            )
            return null
        }

        val retryOnFailure = (taskAnnotation.findArg("retryOnFailure") as? Boolean) ?: false
        val triggerAnnotation =
            function.annotations.firstOrNull { it.isAnnotation(TRIGGER_ANNOTATION) }
        val triggers = if (triggerAnnotation == null) {
            listOf(Triggers.STARTUP)
        } else {
            extractStringList(triggerAnnotation.findArg("value"))
                .filter { it.isNotEmpty() }
                .distinct()
        }

        val processes = if (triggerAnnotation == null) {
            listOf(Processes.MAIN)
        } else {
            val raw = extractStringList(triggerAnnotation.findArg("processes")).distinct()
            if (raw.isEmpty()) {
                logger.error(
                    "@Trigger on task '$taskName' must specify at least one process pattern",
                    symbol = function,
                )
                return null
            }
            raw
        }

        val returnTypeRef = function.returnType ?: run {
            logger.error(
                "@Task function '${function.simpleName.asString()}' must have a resolvable return type",
                symbol = function,
            )
            return null
        }
        val returnType = resolveTypeName(returnTypeRef)

        var paramsValid = true
        val parameters = function.parameters.map { param ->
            extractParameter(param, taskName).also { if (it == null) paramsValid = false }
        }
        if (!paramsValid) return null

        val resolvedParams = parameters.filterNotNull()
        val dependencyNames = resolvedParams
            .filter { it.isTaskDependency }
            .mapNotNull { it.dependencyTaskName }
            .distinct()

        return TaskModel(
            packageName = function.packageName.asString(),
            callTarget = callTarget,
            taskName = taskName,
            triggers = triggers,
            processes = processes,
            failurePolicy = failurePolicy,
            timeoutMs = timeoutMs,
            retryOnFailure = retryOnFailure,
            returnType = returnType,
            parameters = resolvedParams,
            dependencyNames = dependencyNames,
        )
    }

    private fun resolveCallTarget(function: KSFunctionDeclaration): TaskModel.CallTarget? {
        var valid = true
        val simpleName = function.simpleName.asString()

        if (Modifier.PRIVATE in function.modifiers) {
            logger.error("@Task function '$simpleName' must not be private", symbol = function)
            valid = false
        }
        if (function.typeParameters.isNotEmpty()) {
            logger.error(
                "@Task function '$simpleName' must not declare type parameters",
                symbol = function,
            )
            valid = false
        }
        if (function.extensionReceiver != null) {
            logger.error(
                "@Task function '$simpleName' must not be an extension function; " +
                    "declare the receiver as a regular parameter instead",
                symbol = function,
            )
            valid = false
        }

        val parent = function.parentDeclaration
        val target = when (parent) {
            null -> TaskModel.CallTarget.TopLevel(
                packageName = function.packageName.asString(),
                functionName = simpleName,
            )

            is KSClassDeclaration -> resolveObjectParent(function, parent, simpleName).also {
                if (it == null) valid = false
            }

            else -> {
                logger.error(
                    "@Task can only be used on top-level functions or functions inside an object",
                    symbol = function,
                )
                valid = false
                null
            }
        }
        return if (valid) target else null
    }

    private fun resolveObjectParent(
        function: KSFunctionDeclaration,
        parent: KSClassDeclaration,
        simpleName: String,
    ): TaskModel.CallTarget.ObjectMember? {
        if (parent.classKind != ClassKind.OBJECT) {
            logger.error(
                "@Task can only be used on top-level functions or functions inside an object " +
                    "(found inside ${parent.classKind.name.lowercase()} " +
                    "'${parent.simpleName.asString()}')",
                symbol = function,
            )
            return null
        }
        var valid = true
        var ancestor: KSDeclaration? = parent
        while (ancestor != null) {
            if (Modifier.PRIVATE in ancestor.modifiers) {
                logger.error(
                    "Enclosing declaration '${ancestor.simpleName.asString()}' of @Task " +
                        "function '$simpleName' must not be private",
                    symbol = function,
                )
                valid = false
            }
            if (Modifier.INNER in ancestor.modifiers) {
                logger.error(
                    "Enclosing declaration '${ancestor.simpleName.asString()}' of @Task " +
                        "function '$simpleName' must not be an inner class",
                    symbol = function,
                )
                valid = false
            }
            ancestor = ancestor.parentDeclaration
        }
        if (!valid) return null
        return TaskModel.CallTarget.ObjectMember(
            objectClassName = parent.toClassName(),
            functionName = simpleName,
        )
    }

    private fun extractParameter(
        parameter: KSValueParameter,
        ownerTaskName: String,
    ): TaskModel.Parameter? {
        val paramName = parameter.name?.asString() ?: run {
            logger.error("Unnamed parameter on @Task '$ownerTaskName'", symbol = parameter)
            return null
        }

        val taskAnnotation = parameter.annotations.firstOrNull { it.isAnnotation(TASK_ANNOTATION) }
        if (taskAnnotation != null) {
            val depName = (taskAnnotation.findArg("name") as? String)?.trim()
            if (depName.isNullOrEmpty()) {
                logger.error(
                    "@Task on parameter '$paramName' must specify a non-blank task name",
                    symbol = parameter,
                )
                return null
            }
            if (depName == ownerTaskName) {
                logger.error(
                    "Task '$ownerTaskName' cannot depend on itself via parameter '$paramName'",
                    symbol = parameter,
                )
                return null
            }

            val paramTimeout = (taskAnnotation.findArg("timeoutMs") as? Number)?.toLong() ?: 0L
            val paramRetry = (taskAnnotation.findArg("retryOnFailure") as? Boolean) ?: false
            val paramPolicy = extractEnumEntryName(taskAnnotation.findArg("failurePolicy"))
            if (paramTimeout != 0L || paramRetry ||
                (paramPolicy != null && paramPolicy != FailurePolicy.FAIL_FAST.name)
            ) {
                logger.warn(
                    "@Task options (failurePolicy/timeoutMs/retryOnFailure) on parameter " +
                        "'$paramName' have no effect; configure them on the target @Task function",
                    symbol = parameter,
                )
            }

            return TaskModel.Parameter(
                name = paramName,
                type = resolveTypeName(parameter.type),
                isTaskDependency = true,
                dependencyTaskName = depName,
                annotations = emptyList(),
            )
        }

        val forwardedAnnotations = parameter.annotations
            .filter { ann ->
                !ann.isAnnotation(TASK_ANNOTATION) &&
                    !ann.isAnnotation(KOTLIN_SUPPRESS_ANNOTATION)
            }
            .map(::convertToAnnotationSpec)
            .toList()

        return TaskModel.Parameter(
            name = paramName,
            type = resolveTypeName(parameter.type),
            isTaskDependency = false,
            dependencyTaskName = null,
            annotations = forwardedAnnotations,
        )
    }

    private fun resolveTypeName(typeRef: KSTypeReference): TypeName {
        val resolved = typeRef.resolve()
        val typeUseAnnotations = typeRef.annotations
            .filter { !it.isAnnotation(KOTLIN_SUPPRESS_ANNOTATION) }
            .map(::convertToAnnotationSpec)
            .toList()
        return resolveKsType(resolved, typeUseAnnotations)
    }

    private fun resolveKsType(
        ksType: KSType,
        extraAnnotations: List<AnnotationSpec> = emptyList(),
    ): TypeName {
        val base = ksType.toTypeName()
        val rebuilt = if (base is ParameterizedTypeName && ksType.arguments.isNotEmpty()) {
            val resolvedArgs = ksType.arguments.mapIndexed { index, arg ->
                when (arg.variance) {
                    Variance.STAR -> STAR

                    else -> {
                        val inner = arg.type?.let(::resolveTypeName) ?: base.typeArguments[index]
                        when (arg.variance) {
                            Variance.COVARIANT -> WildcardTypeName.producerOf(inner)
                            Variance.CONTRAVARIANT -> WildcardTypeName.consumerOf(inner)
                            else -> inner
                        }
                    }
                }
            }
            base.rawType.parameterizedBy(resolvedArgs).copy(nullable = base.isNullable)
        } else {
            base
        }

        return if (extraAnnotations.isNotEmpty()) {
            rebuilt.copy(annotations = (rebuilt.annotations + extraAnnotations).distinct())
        } else {
            rebuilt
        }
    }

    private fun convertToAnnotationSpec(annotation: KSAnnotation): AnnotationSpec {
        val annotationClass = annotation.annotationType.resolve().toClassName()
        val builder = AnnotationSpec.builder(annotationClass)
        val defaultByName = annotation.defaultArguments.associate {
            it.name?.asString() to it.value
        }

        val explicitArgs = annotation.arguments.filter { arg ->
            val argName = arg.name?.asString() ?: return@filter false
            val value = arg.value ?: return@filter false
            argName !in defaultByName || defaultByName[argName] != value
        }

        explicitArgs.forEach { arg ->
            val argName = arg.name?.asString() ?: return@forEach
            val valueCode = formatAnnotationValue(arg.value) ?: return@forEach
            if (explicitArgs.size == 1 && argName == "value") {
                builder.addMember("%L", valueCode)
            } else {
                builder.addMember("%N = %L", argName, valueCode)
            }
        }
        return builder.build()
    }

    private fun formatAnnotationValue(value: Any?): CodeBlock? = when (value) {
        null -> null

        is String -> CodeBlock.of("%S", value)

        is Char -> CodeBlock.of("'%L'", escapeCharLiteral(value))

        is Boolean, is Byte, is Short, is Int, is Double -> CodeBlock.of("%L", value)

        is Long -> CodeBlock.of("%LL", value)

        is Float -> CodeBlock.of("%LF", value)

        is KSClassDeclaration -> formatClassOrEnum(value)

        is KSType -> {
            val decl = value.declaration
            if (decl is KSClassDeclaration && decl.classKind == ClassKind.ENUM_ENTRY) {
                formatClassOrEnum(decl)
            } else {
                CodeBlock.of("%T::class", value.toClassName())
            }
        }

        is KSAnnotation -> CodeBlock.of("%L", convertToAnnotationSpec(value))

        is List<*> -> {
            val items = value.mapNotNull(::formatAnnotationValue)
            buildCodeBlock {
                add("[")
                items.forEachIndexed { idx, item ->
                    if (idx > 0) add(", ")
                    add("%L", item)
                }
                add("]")
            }
        }

        else -> null
    }

    private fun escapeCharLiteral(value: Char): String = when {
        value == '\'' -> "\\'"
        value == '\\' -> "\\\\"
        value == '\n' -> "\\n"
        value == '\r' -> "\\r"
        value == '\t' -> "\\t"
        value == '\b' -> "\\b"
        value == '$' -> "\\$"
        value.code < 0x20 || value.code == 0x7F -> "\\u%04x".format(value.code)
        else -> value.toString()
    }

    private fun formatClassOrEnum(decl: KSClassDeclaration): CodeBlock? =
        if (decl.classKind == ClassKind.ENUM_ENTRY) {
            val enumClass = (decl.parentDeclaration as? KSClassDeclaration)?.toClassName()
            enumClass?.let { CodeBlock.of("%T.%L", it, decl.simpleName.asString()) }
        } else {
            CodeBlock.of("%T::class", decl.toClassName())
        }

    private fun KSAnnotation.isAnnotation(qualifiedName: String): Boolean =
        annotationType.resolve().declaration.qualifiedName?.asString() == qualifiedName

    private fun KSAnnotation.findArg(name: String): Any? =
        arguments.firstOrNull { it.name?.asString() == name }?.value

    private fun extractEnumEntryName(value: Any?): String? = when (value) {
        is KSClassDeclaration -> value.simpleName.asString()
        is KSType -> value.declaration.simpleName.asString()
        else -> value?.toString()?.substringAfterLast('.')
    }

    private fun extractStringList(value: Any?): List<String> = when (value) {
        is List<*> -> value.filterIsInstance<String>()
        is Array<*> -> value.filterIsInstance<String>()
        is String -> listOf(value)
        else -> emptyList()
    }

    companion object {
        val TASK_ANNOTATION: String = Task::class.java.name
        val TRIGGER_ANNOTATION: String = Trigger::class.java.name
        private const val KOTLIN_SUPPRESS_ANNOTATION = "kotlin.Suppress"
    }
}
