package buildtools.lint.rules

import com.intellij.psi.PsiElement
import dev.detekt.api.Config
import dev.detekt.api.Entity
import dev.detekt.api.Finding
import dev.detekt.api.RequiresAnalysisApi
import dev.detekt.api.Rule
import org.jetbrains.kotlin.analysis.api.KaExperimentalApi
import org.jetbrains.kotlin.analysis.api.KaSession
import org.jetbrains.kotlin.analysis.api.analyze
import org.jetbrains.kotlin.analysis.api.resolution.KaCallableMemberCall
import org.jetbrains.kotlin.analysis.api.resolution.KaImplicitReceiverValue
import org.jetbrains.kotlin.analysis.api.resolution.KaSimpleCall
import org.jetbrains.kotlin.analysis.api.resolution.singleCallOrNull
import org.jetbrains.kotlin.analysis.api.resolution.singleFunctionCallOrNull
import org.jetbrains.kotlin.analysis.api.symbols.KaClassLikeSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaDeclarationSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaFunctionSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaNamedFunctionSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaReceiverParameterSymbol
import org.jetbrains.kotlin.analysis.api.symbols.KaValueParameterSymbol
import org.jetbrains.kotlin.analysis.api.types.KaClassType
import org.jetbrains.kotlin.analysis.api.types.KaType
import org.jetbrains.kotlin.lexer.KtTokens
import org.jetbrains.kotlin.name.CallableId
import org.jetbrains.kotlin.name.ClassId
import org.jetbrains.kotlin.name.FqName
import org.jetbrains.kotlin.name.Name
import org.jetbrains.kotlin.psi.KtCallExpression
import org.jetbrains.kotlin.psi.KtElement
import org.jetbrains.kotlin.psi.KtExpression
import org.jetbrains.kotlin.psi.KtFunctionLiteral
import org.jetbrains.kotlin.psi.KtImportDirective
import org.jetbrains.kotlin.psi.KtLabelReferenceExpression
import org.jetbrains.kotlin.psi.KtLabeledExpression
import org.jetbrains.kotlin.psi.KtLambdaArgument
import org.jetbrains.kotlin.psi.KtLambdaExpression
import org.jetbrains.kotlin.psi.KtNamedFunction
import org.jetbrains.kotlin.psi.KtPackageDirective
import org.jetbrains.kotlin.psi.KtParenthesizedExpression
import org.jetbrains.kotlin.psi.KtQualifiedExpression
import org.jetbrains.kotlin.psi.KtSimpleNameExpression
import org.jetbrains.kotlin.psi.KtUserType
import org.jetbrains.kotlin.psi.KtValueArgument
import org.jetbrains.kotlin.psi.KtValueArgumentList
import org.jetbrains.kotlin.psi.psiUtil.getParentOfType

/**
 * Mirrors Android Studio's `SuspiciousImplicitCoroutineScopeReceiverAccess` inspection: flags
 * implicit accesses to an outer `CoroutineScope` receiver across a suspending lambda or `suspend`
 * function boundary (e.g. calling unqualified `launch` inside `Flow.collect` or `collectLatest`).
 */
class SuspiciousImplicitCoroutineScopeReceiverAccess(config: Config) :
    Rule(
        config,
        "Implicit CoroutineScope receiver accessed from an inner suspending context; " +
            "wrap in coroutineScope { ... } or qualify the outer receiver explicitly.",
    ),
    RequiresAnalysisApi {

    private data class EnclosingLambdaCall(
        val callee: KaFunctionSymbol,
        val parameter: KaValueParameterSymbol,
    )

    override fun visitCallExpression(expression: KtCallExpression) {
        super.visitCallExpression(expression)
        checkExpression(expression)
    }

    override fun visitSimpleNameExpression(expression: KtSimpleNameExpression) {
        super.visitSimpleNameExpression(expression)
        if (shouldSkipNameReference(expression)) return
        checkExpression(expression)
    }

    private fun shouldSkipNameReference(expression: KtSimpleNameExpression): Boolean {
        if (expression is KtLabelReferenceExpression || expression.isInImportOrPackage()) {
            return true
        }
        val parent = expression.parent
        return (parent is KtCallExpression && parent.calleeExpression == expression) ||
            (parent is KtQualifiedExpression && parent.selectorExpression == expression) ||
            parent is KtUserType
    }

    @OptIn(KaExperimentalApi::class)
    private fun checkExpression(expression: KtExpression) {
        if (expression.isInImportOrPackage()) return
        val reported = analyzeWith(expression) {
            val call = expression.resolveToCall()
                ?.singleCallOrNull<KaCallableMemberCall<*, *>>() as? KaSimpleCall<*, *>
                ?: return@analyzeWith false
            val implicitReceiver = findCoroutineScopeImplicitReceiver(call)
                ?: return@analyzeWith false
            val receiverOwner = when (val sym = implicitReceiver.symbol) {
                is KaClassLikeSymbol -> sym
                is KaReceiverParameterSymbol -> sym.owningCallableSymbol
                else -> return@analyzeWith false
            }
            hasSuspendBoundaryInPath(expression, receiverOwner)
        }
        if (reported) {
            val target = (expression as? KtCallExpression)?.calleeExpression ?: expression
            report(
                Finding(
                    Entity.from(target),
                    "Suspicious implicit 'CoroutineScope' receiver access in suspending context. " +
                        "Use coroutineScope { ... } for structured concurrency or qualify the " +
                        "outer receiver explicitly (e.g. this@coroutineScope).",
                ),
            )
        }
    }

    @OptIn(KaExperimentalApi::class)
    private fun KaSession.findCoroutineScopeImplicitReceiver(
        call: KaSimpleCall<*, *>,
    ): KaImplicitReceiverValue? {
        val scopeType = findClass(COROUTINE_SCOPE_CLASS_ID)?.defaultType ?: return null
        val symbol = call.signature.symbol

        val extReceiver = call.extensionReceiver as? KaImplicitReceiverValue
        if (extReceiver != null && extReceiver.type.isSubtypeOf(scopeType)) {
            val declaredExt = symbol.receiverParameter?.returnType
            if (declaredExt != null && declaredExt.semanticallyEquals(scopeType)) {
                return extReceiver
            }
        }

        val dispatchReceiver = call.dispatchReceiver as? KaImplicitReceiverValue
        if (dispatchReceiver != null && dispatchReceiver.type.isSubtypeOf(scopeType)) {
            val ownerClass = symbol.fakeOverrideOriginal.containingSymbol as? KaClassLikeSymbol
            val ownerType = ownerClass?.defaultType
            if (ownerType != null && ownerType.semanticallyEquals(scopeType)) {
                return dispatchReceiver
            }
        }
        return null
    }

    private fun KaSession.hasSuspendBoundaryInPath(
        expression: KtExpression,
        receiverOwner: KaDeclarationSymbol,
    ): Boolean {
        val ownerPsi = receiverOwner.psi
        var current: PsiElement? = expression.parent
        while (current != null && current != ownerPsi) {
            when (current) {
                is KtFunctionLiteral -> {
                    if (current.symbol == receiverOwner) return false
                    val enclosing = resolveEnclosingLambdaCall(current)
                    if (enclosing != null &&
                        !enclosing.isInlined() &&
                        isSuspendParameter(enclosing.parameter) &&
                        !isAllowedSelectCallee(enclosing.callee)
                    ) {
                        return true
                    }
                }

                is KtNamedFunction -> {
                    if (current.hasModifier(KtTokens.SUSPEND_KEYWORD)) return true
                }
            }
            current = current.parent
        }
        return false
    }

    @OptIn(KaExperimentalApi::class)
    private fun KaSession.resolveEnclosingLambdaCall(
        functionLiteral: KtFunctionLiteral,
    ): EnclosingLambdaCall? {
        val lambdaExpr = functionLiteral.parent as? KtLambdaExpression ?: return null
        var argExpr: KtExpression = lambdaExpr
        while (
            argExpr.parent is KtLabeledExpression ||
            argExpr.parent is KtParenthesizedExpression
        ) {
            argExpr = argExpr.parent as KtExpression
        }
        val callExpr = when (val p = argExpr.parent) {
            is KtLambdaArgument -> p.parent as? KtCallExpression
            is KtValueArgument -> (p.parent as? KtValueArgumentList)?.parent as? KtCallExpression
            else -> null
        } ?: return null
        val call = callExpr.resolveToCall()?.singleFunctionCallOrNull() ?: return null
        val paramSymbol = call.valueArgumentMapping[argExpr]?.symbol ?: return null
        return EnclosingLambdaCall(call.signature.symbol, paramSymbol)
    }

    private fun EnclosingLambdaCall.isInlined(): Boolean {
        val named = callee as? KaNamedFunctionSymbol ?: return false
        return named.isInline && !parameter.isNoinline && !parameter.isCrossinline
    }

    private fun KaSession.isSuspendParameter(parameter: KaValueParameterSymbol): Boolean {
        val paramType = parameter.returnType
        if (paramType.isSuspendFunctionType) return true
        if (!paramType.isFunctionalInterface) return false
        val classSymbol = (paramType as? KaClassType)?.symbol ?: return false
        val samType = classSymbol.samConstructor?.valueParameters?.singleOrNull()?.returnType
            ?: return false
        return samType.isSuspendFunctionType
    }

    private fun isAllowedSelectCallee(callee: KaFunctionSymbol): Boolean {
        val id = callee.callableId ?: return false
        return id == SELECT_BUILDER_INVOKE_ID || id == SELECT_ON_TIMEOUT_ID
    }

    private fun PsiElement.isInImportOrPackage(): Boolean =
        getParentOfType<KtImportDirective>(strict = false) != null ||
            getParentOfType<KtPackageDirective>(strict = false) != null

    // session.analyze requires -Xcontext-parameters; isolate receiver-based analyze here.
    @Suppress("DEPRECATION")
    private inline fun <R> analyzeWith(
        element: KtElement,
        crossinline action: KaSession.() -> R,
    ): R = analyze(element) { action() }

    companion object {
        private val COROUTINES_PKG = FqName("kotlinx.coroutines")
        private val SELECTS_PKG = FqName("kotlinx.coroutines.selects")
        private val COROUTINE_SCOPE_CLASS_ID =
            ClassId(COROUTINES_PKG, Name.identifier("CoroutineScope"))
        private val SELECT_BUILDER_CLASS_ID =
            ClassId(SELECTS_PKG, Name.identifier("SelectBuilder"))
        private val SELECT_BUILDER_INVOKE_ID =
            CallableId(SELECT_BUILDER_CLASS_ID, Name.identifier("invoke"))
        private val SELECT_ON_TIMEOUT_ID =
            CallableId(SELECTS_PKG, Name.identifier("onTimeout"))
    }
}
