package com.github.asl.startup.ksp

import com.google.devtools.ksp.processing.CodeGenerator
import com.google.devtools.ksp.processing.KSPLogger
import com.google.devtools.ksp.processing.Resolver
import com.google.devtools.ksp.processing.SymbolProcessor
import com.google.devtools.ksp.symbol.KSAnnotated
import com.google.devtools.ksp.symbol.KSFunctionDeclaration
import com.google.devtools.ksp.validate

/**
 * KSP2 symbol processor that transforms `@Task`-annotated Kotlin functions into compile-time
 * Hilt `@Module`s wired via `@Singleton @TaskName(...) TaskCompute<T>` and
 * `@IntoMap @StringKey(...) TaskRegistration`.
 */
class StartupTaskProcessor(codeGenerator: CodeGenerator, private val logger: KSPLogger) :
    SymbolProcessor {
    private val extractor = TaskModelExtractor(logger)
    private val emitter = HiltTaskModuleEmitter(codeGenerator, logger)
    private val seenTaskNames = LinkedHashMap<String, String>()
    private val processedFunctions = HashSet<String>()
    private val reportedTriggerOnly = HashSet<String>()

    override fun process(resolver: Resolver): List<KSAnnotated> {
        val deferred = ArrayList<KSAnnotated>()

        resolver.getSymbolsWithAnnotation(TaskModelExtractor.TRIGGER_ANNOTATION)
            .filterIsInstance<KSFunctionDeclaration>()
            .forEach { fn ->
                val hasTask = fn.annotations.any {
                    it.annotationType.resolve().declaration.qualifiedName?.asString() ==
                        TaskModelExtractor.TASK_ANNOTATION
                }
                if (!hasTask && reportedTriggerOnly.add(buildFunctionIdentity(fn))) {
                    logger.error(
                        "@Trigger can only be applied to functions also annotated with @Task",
                        symbol = fn,
                    )
                }
            }

        val taskFunctions = resolver
            .getSymbolsWithAnnotation(TaskModelExtractor.TASK_ANNOTATION)
            .filterIsInstance<KSFunctionDeclaration>()

        for (function in taskFunctions) {
            val functionKey = buildFunctionIdentity(function)
            if (functionKey in processedFunctions) continue

            if (!function.validate(apiFeatures = apiFeatures)) {
                deferred.add(function)
                continue
            }

            val taskModel = extractor.extract(function) ?: continue
            val previousOwner = seenTaskNames.putIfAbsent(taskModel.taskName, functionKey)
            if (previousOwner != null && previousOwner != functionKey) {
                logger.error(
                    "Duplicate @Task name '${taskModel.taskName}' (already declared by $previousOwner)",
                    symbol = function,
                )
                continue
            }

            processedFunctions.add(functionKey)
            emitter.emit(function, taskModel)
        }

        return deferred
    }

    private fun buildFunctionIdentity(function: KSFunctionDeclaration): String {
        val pkg = function.packageName.asString()
        val qName = function.qualifiedName?.asString() ?: "$pkg.${function.simpleName.asString()}"
        val params = function.parameters.joinToString(",") {
            it.type.resolve().declaration.qualifiedName?.asString() ?: it.type.toString()
        }
        val file = function.containingFile?.fileName ?: "unknown"
        return "$qName($params)@$file"
    }
}
