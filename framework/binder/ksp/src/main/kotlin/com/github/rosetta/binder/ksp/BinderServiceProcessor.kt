package com.github.rosetta.binder.ksp

import com.github.rosetta.binder.annotations.BinderService
import com.google.devtools.ksp.processing.Resolver
import com.google.devtools.ksp.processing.SymbolProcessor
import com.google.devtools.ksp.processing.SymbolProcessorEnvironment
import com.google.devtools.ksp.symbol.ClassKind
import com.google.devtools.ksp.symbol.KSAnnotated
import com.google.devtools.ksp.symbol.KSClassDeclaration

/**
 * Generates `<Name>Binder.kt` (multiplexed non-blocking `Proxy` + `Stub`) for every Kotlin
 * interface annotated with [BinderService].
 */
class BinderServiceProcessor(env: SymbolProcessorEnvironment) : SymbolProcessor {
    private val codeGenerator = env.codeGenerator
    private val logger = env.logger
    private val parser = BinderContractParser(logger)
    private val processed = mutableSetOf<String>()

    override fun process(resolver: Resolver): List<KSAnnotated> {
        val symbols = resolver.getSymbolsWithAnnotation(BinderService::class.java.name).toList()
        for (symbol in symbols) {
            if (symbol !is KSClassDeclaration || symbol.classKind != ClassKind.INTERFACE) {
                logger.error("@BinderService can only annotate Kotlin interfaces", symbol)
                continue
            }
            val fqName = symbol.qualifiedName?.asString() ?: continue
            if (!processed.add(fqName)) continue
            val spec = parser.parse(symbol) ?: continue
            BinderCodeGen.emit(spec, codeGenerator)
        }
        return emptyList()
    }
}
