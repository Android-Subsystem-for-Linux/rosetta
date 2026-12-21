package buildtools.lint.unused

import com.intellij.psi.PsiElement
import org.jetbrains.kotlin.analysis.api.KaExperimentalApi
import org.jetbrains.kotlin.analysis.api.KaSession
import org.jetbrains.kotlin.analysis.api.resolution.KaDelegatedPropertyCall
import org.jetbrains.kotlin.analysis.api.resolution.KaForLoopCall
import org.jetbrains.kotlin.analysis.api.resolution.KaSimpleCall
import org.jetbrains.kotlin.analysis.api.resolution.calls
import org.jetbrains.kotlin.analysis.api.symbols.KaCallableSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaConstructorSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaEnumEntrySymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaNamedClassSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaNamedFunctionSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaPropertyAccessorSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaPropertySymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaTypeAliasSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaValueParameterSymbol
import org.jetbrains.kotlin.analysis.api.types.KaClassType
import org.jetbrains.kotlin.analysis.api.types.KaFunctionType
import org.jetbrains.kotlin.analysis.api.types.KaType
import org.jetbrains.kotlin.analysis.api.types.KaTypeParameterType
import org.jetbrains.kotlin.idea.references.KtReference
import org.jetbrains.kotlin.kdoc.psi.api.KDoc
import org.jetbrains.kotlin.lexer.KtTokens
import org.jetbrains.kotlin.psi.KtAnnotationEntry
import org.jetbrains.kotlin.psi.KtArrayAccessExpression
import org.jetbrains.kotlin.psi.KtBinaryExpression
import org.jetbrains.kotlin.psi.KtBlockExpression
import org.jetbrains.kotlin.psi.KtCallElement
import org.jetbrains.kotlin.psi.KtCallableReferenceExpression
import org.jetbrains.kotlin.psi.KtClassLiteralExpression
import org.jetbrains.kotlin.psi.KtClassOrObject
import org.jetbrains.kotlin.psi.KtCollectionLiteralExpression
import org.jetbrains.kotlin.psi.KtConstructorDelegationCall
import org.jetbrains.kotlin.psi.KtDestructuringDeclarationEntry
import org.jetbrains.kotlin.psi.KtExpression
import org.jetbrains.kotlin.psi.KtFile
import org.jetbrains.kotlin.psi.KtForExpression
import org.jetbrains.kotlin.psi.KtImportDirective
import org.jetbrains.kotlin.psi.KtNameReferenceExpression
import org.jetbrains.kotlin.psi.KtObjectDeclaration
import org.jetbrains.kotlin.psi.KtOperationReferenceExpression
import org.jetbrains.kotlin.psi.KtPackageDirective
import org.jetbrains.kotlin.psi.KtParenthesizedExpression
import org.jetbrains.kotlin.psi.KtPropertyDelegate
import org.jetbrains.kotlin.psi.KtQualifiedExpression
import org.jetbrains.kotlin.psi.KtReferenceExpression
import org.jetbrains.kotlin.psi.KtSuperTypeCallEntry
import org.jetbrains.kotlin.psi.KtSuperTypeEntry
import org.jetbrains.kotlin.psi.KtTreeVisitorVoid
import org.jetbrains.kotlin.psi.KtTypeReference
import org.jetbrains.kotlin.psi.KtUnaryExpression
import org.jetbrains.kotlin.psi.KtWhenConditionInRange

/**
 * Resolves semantic symbol references (reads, pure writes, and bulk enum accesses) in a [KtFile]
 * and computes canonical cross-target symbol IDs via the Kotlin Analysis API.
 */
internal object KotlinReferenceCollector {
    fun collect(
        session: KaSession,
        ktFile: KtFile,
        declIdByPsi: Map<PsiElement, String>,
        refs: MutableSet<SymbolIndexFormat.Ref>,
    ) {
        with(session) {
            ktFile.accept(object : KtTreeVisitorVoid() {
                override fun visitImportDirective(importDirective: KtImportDirective) = Unit

                override fun visitPackageDirective(directive: KtPackageDirective) = Unit

                override fun visitElement(element: PsiElement) {
                    if (element is KDoc) return
                    super.visitElement(element)
                    recordElementRefs(element, declIdByPsi, refs)
                }
            })
        }
    }

    @OptIn(KaExperimentalApi::class)
    fun canonicalSymbolId(session: KaSession, symbol: KaSymbol): String? = with(session) {
        when (symbol) {
            is KaNamedClassSymbol -> symbol.classId?.let { "CLASS:${it.asString()}" }

            is KaTypeAliasSymbol -> symbol.classId?.let { "TYPEALIAS:${it.asString()}" }

            is KaEnumEntrySymbol -> {
                val cid = symbol.callableId?.classId?.asString() ?: return null
                "ENUM_ENTRY:$cid#${symbol.name.asString()}"
            }

            is KaPropertySymbol -> {
                val cid = symbol.callableId ?: return null
                val owner = cid.classId?.asString() ?: cid.packageName.asString().replace('.', '/')
                val recv = symbol.receiverParameter?.returnType?.let { canonicalType(it) }.orEmpty()
                val prefix = if (recv.isNotEmpty()) "$recv." else ""
                "PROP:$owner#$prefix${cid.callableName.asString()}"
            }

            is KaNamedFunctionSymbol -> {
                val cid = symbol.callableId ?: return null
                val owner = cid.classId?.asString() ?: cid.packageName.asString().replace('.', '/')
                val recv = symbol.receiverParameter?.returnType?.let { canonicalType(it) }.orEmpty()
                val prefix = if (recv.isNotEmpty()) "$recv." else ""
                val params = symbol.valueParameters.joinToString(",") { p ->
                    val t = canonicalType(p.returnType)
                    if (p.isVararg) "vararg:$t" else t
                }
                "FUN:$owner#$prefix${cid.callableName.asString()}($params)"
            }

            is KaConstructorSymbol -> {
                val owner = symbol.containingClassId?.asString() ?: return null
                val params = symbol.valueParameters.joinToString(",") { p ->
                    val t = canonicalType(p.returnType)
                    if (p.isVararg) "vararg:$t" else t
                }
                "CTOR:$owner#($params)"
            }

            else -> null
        }
    }

    @OptIn(KaExperimentalApi::class)
    fun collectOverriddenIds(session: KaSession, symbol: KaCallableSymbol): List<String> =
        with(session) {
            symbol.allOverriddenSymbols
                .mapNotNull { canonicalSymbolId(session, it) }
                .distinct()
                .toList()
        }

    @OptIn(KaExperimentalApi::class)
    private fun KaSession.recordElementRefs(
        element: PsiElement,
        declIdByPsi: Map<PsiElement, String>,
        refs: MutableSet<SymbolIndexFormat.Ref>,
    ) {
        val resolved = ArrayList<KaSymbol>(4)
        when (element) {
            is KtReferenceExpression -> {
                for (ref in element.references) {
                    if (ref is KtReference) resolved.addAll(ref.resolveToSymbols())
                }
            }

            is KtTypeReference -> element.resolveSymbol()?.let(resolved::add)

            is KtClassLiteralExpression -> {
                val sym = element.resolveSymbol()
                sym?.let(resolved::add)
                if (sym is KaNamedClassSymbol && sym.classKind.name == "ENUM_CLASS") {
                    val enumTarget = sym.psi?.let(declIdByPsi::get)
                        ?: sym.classId?.asString()?.let { "CLASS:$it" }
                    enumTarget?.let { target ->
                        val caller = enclosingDeclId(element, declIdByPsi)
                        refs += SymbolIndexFormat.Ref(caller, target, "ENUM_ALL")
                    }
                }
            }

            is KtAnnotationEntry -> element.resolveSymbol()?.let(resolved::add)

            is KtSuperTypeCallEntry -> element.resolveSymbol()?.let(resolved::add)

            is KtSuperTypeEntry -> element.resolveSymbol()?.let(resolved::add)

            is KtConstructorDelegationCall -> element.resolveSymbol()?.let(resolved::add)

            is KtCallElement -> {
                element.resolveSymbol()?.let(resolved::add)
                element.resolveToCall()?.calls?.forEach { call ->
                    if (call is KaSimpleCall<*, *>) resolved.add(call.signature.symbol)
                }
            }

            is KtCallableReferenceExpression -> element.resolveSymbol()?.let(resolved::add)

            is KtArrayAccessExpression -> element.resolveSymbol()?.let(resolved::add)

            is KtCollectionLiteralExpression -> element.resolveSymbol()?.let(resolved::add)

            is KtWhenConditionInRange -> element.resolveSymbol()?.let(resolved::add)

            is KtDestructuringDeclarationEntry -> element.resolveSymbol()?.let(resolved::add)

            is KtForExpression -> {
                val loopCall: KaForLoopCall? = element.resolveCall()
                if (loopCall != null) {
                    resolved.add(loopCall.iteratorCall.signature.symbol)
                    resolved.add(loopCall.hasNextCall.signature.symbol)
                    resolved.add(loopCall.nextCall.signature.symbol)
                }
            }

            is KtPropertyDelegate -> {
                val delegateCall: KaDelegatedPropertyCall? = element.resolveCall()
                if (delegateCall != null) {
                    resolved.add(delegateCall.valueGetterCall.signature.symbol)
                    delegateCall.valueSetterCall?.let { resolved.add(it.signature.symbol) }
                    delegateCall.provideDelegateCall?.let { resolved.add(it.signature.symbol) }
                }
            }

            else -> return
        }
        if (resolved.isEmpty()) return

        val callerId = enclosingDeclId(element, declIdByPsi)
        val isWriteSite = element is KtNameReferenceExpression && isWriteOnlyAccess(element)
        val isOpRef = element is KtOperationReferenceExpression

        for (symbol in resolved) {
            recordEnumBulkIfApplicable(symbol, callerId, declIdByPsi, refs)
            for (targetId in expandTargetIds(symbol, declIdByPsi)) {
                if (isSelfReferenceId(element, targetId, declIdByPsi)) continue
                val isProp = targetId.startsWith("PROP:") || "|PROP:" in targetId
                val refKind = when {
                    isProp && isWriteSite -> "WRITE"
                    isProp && isOpRef -> continue
                    else -> "READ"
                }
                refs += SymbolIndexFormat.Ref(callerId, targetId, refKind)
            }
        }
    }

    private fun KaSession.recordEnumBulkIfApplicable(
        symbol: KaSymbol,
        callerId: String,
        declIdByPsi: Map<PsiElement, String>,
        refs: MutableSet<SymbolIndexFormat.Ref>,
    ) {
        val name = when (symbol) {
            is KaPropertySymbol -> symbol.name.asString()
            is KaNamedFunctionSymbol -> symbol.name.asString()
            else -> return
        }
        if (name != "entries" && name != "values" && name != "valueOf") return
        val owner = symbol.containingSymbol as? KaNamedClassSymbol ?: return
        if (owner.classKind.name == "ENUM_CLASS") {
            val enumTarget = owner.psi?.let(declIdByPsi::get)
                ?: owner.classId?.asString()?.let { "CLASS:$it" }
            enumTarget?.let { refs += SymbolIndexFormat.Ref(callerId, it, "ENUM_ALL") }
        }
    }

    @OptIn(KaExperimentalApi::class)
    private fun KaSession.expandTargetIds(
        symbol: KaSymbol,
        declIdByPsi: Map<PsiElement, String>,
    ): List<String> {
        val out = ArrayList<String>(4)

        fun resolveId(sym: KaSymbol): String? =
            sym.psi?.let(declIdByPsi::get) ?: canonicalSymbolId(this, sym)

        fun addClassOwner(owner: KaSymbol?) {
            val cls = owner as? KaNamedClassSymbol ?: return
            if (cls.classKind.name == "COMPANION_OBJECT") {
                addClassOwner(cls.containingSymbol)
            } else {
                resolveId(cls)?.let(out::add)
            }
        }

        when (symbol) {
            is KaPropertyAccessorSymbol -> {
                (symbol.containingSymbol as? KaPropertySymbol)?.let { prop ->
                    resolveId(prop)?.let(out::add)
                    resolveId(prop.fakeOverrideOriginal)?.let(out::add)
                    addClassOwner(prop.containingSymbol)
                }
            }

            is KaConstructorSymbol -> {
                resolveId(symbol)?.let(out::add)
                addClassOwner(symbol.containingSymbol)
            }

            is KaValueParameterSymbol -> {
                symbol.primaryConstructorProperty?.let { prop ->
                    resolveId(prop)?.let(out::add)
                    addClassOwner(prop.containingSymbol)
                }
            }

            is KaEnumEntrySymbol -> {
                resolveId(symbol)?.let(out::add)
                addClassOwner(symbol.containingSymbol)
            }

            is KaTypeAliasSymbol -> {
                resolveId(symbol)?.let(out::add)
                (symbol.expandedType.fullyExpandedType as? KaClassType)?.let { ct ->
                    addClassOwner(ct.symbol)
                }
            }

            is KaNamedClassSymbol -> addClassOwner(symbol)

            is KaCallableSymbol -> {
                resolveId(symbol)?.let(out::add)
                val orig = symbol.fakeOverrideOriginal
                if (orig !== symbol) resolveId(orig)?.let(out::add)
                addClassOwner(symbol.containingSymbol)
            }

            else -> resolveId(symbol)?.let(out::add)
        }
        return out.distinct()
    }

    @OptIn(KaExperimentalApi::class)
    private fun KaSession.canonicalType(type: KaType): String {
        val expanded = type.fullyExpandedType
        return when (expanded) {
            is KaFunctionType -> {
                val arity = expanded.parameterTypes.size + if (expanded.hasReceiver) 1 else 0
                if (expanded.isSuspend) "kotlin/SuspendFunction$arity" else "kotlin/Function$arity"
            }

            is KaClassType -> expanded.classId.asString()

            is KaTypeParameterType -> {
                val bound = expanded.symbol.upperBounds.firstOrNull()
                if (bound != null && bound !is KaTypeParameterType) {
                    canonicalType(bound)
                } else {
                    "kotlin/Any"
                }
            }

            else -> "*"
        }
    }

    private fun isSelfReferenceId(
        ref: PsiElement,
        targetId: String,
        declIdByPsi: Map<PsiElement, String>,
    ): Boolean {
        var cursor: PsiElement? = ref
        while (cursor != null) {
            if (declIdByPsi[cursor] == targetId) {
                if (cursor is KtClassOrObject) {
                    var inner: PsiElement? = ref
                    while (inner != null && inner != cursor) {
                        if (inner is KtObjectDeclaration &&
                            inner.isCompanion() &&
                            inner.parent?.parent == cursor
                        ) {
                            return false
                        }
                        inner = inner.parent
                    }
                }
                return true
            }
            cursor = cursor.parent
        }
        return false
    }

    private fun enclosingDeclId(element: PsiElement, declIdByPsi: Map<PsiElement, String>): String {
        var cursor: PsiElement? = element.parent
        while (cursor != null) {
            declIdByPsi[cursor]?.let { return it }
            cursor = cursor.parent
        }
        return ""
    }

    private fun isWriteOnlyAccess(expr: KtNameReferenceExpression): Boolean {
        var wrapped: KtExpression = expr
        while (true) {
            val parent = wrapped.parent
            wrapped = when {
                parent is KtParenthesizedExpression -> parent
                parent is KtQualifiedExpression && parent.selectorExpression == wrapped -> parent
                else -> break
            }
        }
        val parent = wrapped.parent
        if (parent is KtBinaryExpression && parent.left == wrapped) {
            val token = parent.operationToken
            if (token == KtTokens.EQ || token in COMPOUND_ASSIGN_TOKENS) return true
        }
        if (parent is KtUnaryExpression && parent.baseExpression == wrapped) {
            val token = parent.operationToken
            if ((token == KtTokens.PLUSPLUS || token == KtTokens.MINUSMINUS) &&
                parent.parent is KtBlockExpression
            ) {
                return true
            }
        }
        return false
    }

    private val COMPOUND_ASSIGN_TOKENS = setOf(
        KtTokens.PLUSEQ,
        KtTokens.MINUSEQ,
        KtTokens.MULTEQ,
        KtTokens.DIVEQ,
        KtTokens.PERCEQ,
    )
}
