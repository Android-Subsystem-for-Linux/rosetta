package buildtools.lint.checks

import com.android.tools.lint.client.api.UElementHandler
import com.android.tools.lint.detector.api.Category
import com.android.tools.lint.detector.api.Detector
import com.android.tools.lint.detector.api.Implementation
import com.android.tools.lint.detector.api.Issue
import com.android.tools.lint.detector.api.JavaContext
import com.android.tools.lint.detector.api.Scope
import com.android.tools.lint.detector.api.Severity
import com.android.tools.lint.detector.api.SourceCodeScanner
import com.intellij.psi.PsiClass
import com.intellij.psi.PsiElement
import com.intellij.psi.PsiMethod
import org.jetbrains.kotlin.lexer.KtTokens
import org.jetbrains.kotlin.psi.KtFunctionLiteral
import org.jetbrains.kotlin.psi.KtLambdaExpression
import org.jetbrains.kotlin.psi.KtNamedFunction
import org.jetbrains.kotlin.psi.KtPostfixExpression
import org.jetbrains.uast.UBinaryExpression
import org.jetbrains.uast.UCallExpression
import org.jetbrains.uast.UCatchClause
import org.jetbrains.uast.UClass
import org.jetbrains.uast.UElement
import org.jetbrains.uast.UImportStatement
import org.jetbrains.uast.ULambdaExpression
import org.jetbrains.uast.UMethod
import org.jetbrains.uast.UPostfixExpression
import org.jetbrains.uast.UReturnExpression
import org.jetbrains.uast.USimpleNameReferenceExpression
import org.jetbrains.uast.UThrowExpression
import org.jetbrains.uast.UTryExpression
import org.jetbrains.uast.UastBinaryOperator
import org.jetbrains.uast.getParentOfType
import org.jetbrains.uast.visitor.AbstractUastVisitor

/**
 * Custom Kotlin policy checks not covered natively by Qodana/IntelliJ or built-in Android Lint:
 * forbidden thread/executor APIs, production `!!`, explicit GC calls, String referential equality,
 * swallowed exceptions, `printStackTrace()`, return/throw from `finally`, `GlobalScope`,
 * `Thread.sleep` in suspending contexts, and unguarded `suspend` calls inside `finally`.
 */
class KotlinPolicyDetector :
    Detector(),
    SourceCodeScanner {

    override fun getApplicableUastTypes(): List<Class<out UElement>> = listOf(
        UCallExpression::class.java,
        USimpleNameReferenceExpression::class.java,
        UPostfixExpression::class.java,
        UBinaryExpression::class.java,
        UCatchClause::class.java,
        UTryExpression::class.java,
    )

    override fun createUastHandler(context: JavaContext): UElementHandler =
        Handler(context, isTestSource(context))

    private class Handler(private val context: JavaContext, private val isTest: Boolean) :
        UElementHandler() {

        override fun visitSimpleNameReferenceExpression(node: USimpleNameReferenceExpression) {
            if (node.getParentOfType<UImportStatement>() != null) return
            val resolved = node.resolve()
            if (resolved is PsiClass) {
                val fqn = resolved.qualifiedName ?: return
                if (fqn == GLOBAL_SCOPE_FQN) {
                    context.report(
                        GLOBAL_COROUTINE_USAGE,
                        node,
                        context.getLocation(node),
                        "Avoid GlobalScope; launch coroutines in a structured CoroutineScope.",
                    )
                } else if (!isTest) {
                    FORBIDDEN_IMPORTS[fqn]?.let { reason ->
                        context.report(
                            FORBIDDEN_IMPORT,
                            node,
                            context.getLocation(node),
                            reason,
                        )
                    }
                }
            }
        }

        override fun visitPostfixExpression(node: UPostfixExpression) {
            if (isTest) return
            val kt = node.sourcePsi as? KtPostfixExpression ?: return
            if (kt.operationToken == KtTokens.EXCLEXCL) {
                context.report(
                    UNSAFE_CALL_ON_NULLABLE_TYPE,
                    node,
                    context.getLocation(node),
                    "Avoid `!!` in production code; handle nullability explicitly or use " +
                        "requireNotNull/checkNotNull.",
                )
            }
        }

        override fun visitBinaryExpression(node: UBinaryExpression) {
            val op = node.operator
            if (op != UastBinaryOperator.IDENTITY_EQUALS &&
                op != UastBinaryOperator.IDENTITY_NOT_EQUALS
            ) {
                return
            }
            val leftType = node.leftOperand.getExpressionType()?.canonicalText
            val rightType = node.rightOperand.getExpressionType()?.canonicalText
            if (leftType == STRING_FQN || rightType == STRING_FQN) {
                context.report(
                    AVOID_REFERENTIAL_EQUALITY,
                    node,
                    context.getLocation(node),
                    "Avoid referential equality (`===`/`!==`) on String; use `==`/`!=`.",
                )
            }
        }

        override fun visitCallExpression(node: UCallExpression) {
            val method = node.resolve() ?: return
            val name = method.name
            val ownerFqn = method.containingClass?.qualifiedName.orEmpty()

            if (!isTest) {
                val callFqn = resolveCallableFqn(method, ownerFqn)
                FORBIDDEN_IMPORTS[callFqn]?.let { reason ->
                    context.report(FORBIDDEN_IMPORT, node, context.getLocation(node), reason)
                }
            }

            if (name == "gc" &&
                (ownerFqn == "java.lang.System" || ownerFqn == "java.lang.Runtime")
            ) {
                context.report(
                    EXPLICIT_GC_CALL,
                    node,
                    context.getLocation(node),
                    "Avoid explicit garbage collection calls.",
                )
            } else if (name == "printStackTrace" && isThrowableMethod(method)) {
                context.report(
                    PRINT_STACK_TRACE,
                    node,
                    context.getLocation(node),
                    "Do not call printStackTrace(); log or propagate the exception.",
                )
            } else if (name == "sleep" && ownerFqn == "java.lang.Thread" &&
                isInSuspendContext(node)
            ) {
                context.report(
                    SLEEP_INSTEAD_OF_DELAY,
                    node,
                    context.getLocation(node),
                    "Use kotlinx.coroutines.delay instead of Thread.sleep in a suspending context.",
                )
            }
        }

        override fun visitCatchClause(node: UCatchClause) {
            val param = node.parameters.firstOrNull() ?: return
            val paramName = param.name
            if (ALLOWED_IGNORED_NAMES.matches(paramName)) return
            val typeNames = node.types.map { it.presentableText }
            if (typeNames.any { it in IGNORED_EXCEPTION_TYPES }) return
            val paramPsi = param.sourcePsi ?: param.javaPsi ?: return
            var used = false
            node.body.accept(
                object : AbstractUastVisitor() {
                    override fun visitSimpleNameReferenceExpression(
                        node: USimpleNameReferenceExpression,
                    ): Boolean {
                        val target = node.resolve()
                        if (target == param.javaPsi || target == paramPsi ||
                            (node.identifier == paramName && target?.navigationElement == paramPsi)
                        ) {
                            used = true
                        }
                        return used
                    }
                },
            )
            if (!used) {
                context.report(
                    SWALLOWED_EXCEPTION,
                    node,
                    context.getLocation(node),
                    "Caught exception `$paramName` is swallowed; log/rethrow or name it `_`.",
                )
            }
        }

        override fun visitTryExpression(node: UTryExpression) {
            val finallyClause = node.finallyClause ?: return
            finallyClause.accept(
                object : AbstractUastVisitor() {
                    override fun visitClass(node: UClass): Boolean = true

                    override fun visitMethod(node: UMethod): Boolean = true

                    override fun visitReturnExpression(node: UReturnExpression): Boolean {
                        if (!isInsideNestedLambda(node, finallyClause)) {
                            context.report(
                                RETURN_FROM_FINALLY,
                                node,
                                context.getLocation(node),
                                "Do not return from finally; it discards thrown exceptions.",
                            )
                        }
                        return false
                    }

                    override fun visitThrowExpression(node: UThrowExpression): Boolean {
                        if (!isInsideNestedLambda(node, finallyClause)) {
                            context.report(
                                THROWING_EXCEPTION_FROM_FINALLY,
                                node,
                                context.getLocation(node),
                                "Do not throw from finally; it masks the original exception.",
                            )
                        }
                        return false
                    }

                    override fun visitCallExpression(node: UCallExpression): Boolean {
                        if (isWithContextNonCancellable(node)) return true
                        val resolved = node.resolve() ?: return false
                        if (isSuspendMethod(resolved)) {
                            context.report(
                                SUSPEND_FUN_IN_FINALLY_SECTION,
                                node,
                                context.getLocation(node),
                                "Calling suspend `${resolved.name}` in finally without " +
                                    "`withContext(NonCancellable)` may be skipped on cancellation.",
                            )
                        }
                        return false
                    }
                },
            )
        }

        private fun isThrowableMethod(method: PsiMethod): Boolean =
            context.evaluator.extendsClass(method.containingClass, "java.lang.Throwable", false)

        private fun resolveCallableFqn(method: PsiMethod, ownerFqn: String): String {
            val pkg = ownerFqn.substringBeforeLast('.', "")
            return if (pkg.isEmpty()) method.name else "$pkg.${method.name}"
        }

        private fun isSuspendMethod(method: PsiMethod): Boolean {
            val params = method.parameterList.parameters
            val lastType = params.lastOrNull()?.type?.canonicalText ?: return false
            return lastType.startsWith("kotlin.coroutines.Continuation")
        }

        private fun isInSuspendContext(node: UElement): Boolean {
            var cur: PsiElement? = node.sourcePsi
            while (cur != null) {
                when (cur) {
                    is KtNamedFunction -> return cur.hasModifier(KtTokens.SUSPEND_KEYWORD)

                    is KtFunctionLiteral -> {
                        val lambda = cur.parent as? KtLambdaExpression
                        if (lambda != null && isSuspendLambdaPsi(lambda)) return true
                    }
                }
                cur = cur.parent
            }
            return false
        }

        private fun isSuspendLambdaPsi(lambda: KtLambdaExpression): Boolean {
            var p: PsiElement? = lambda.parent
            while (p != null && p !is KtNamedFunction) {
                if (p is org.jetbrains.kotlin.psi.KtCallExpression) {
                    val callee = p.calleeExpression?.text
                    if (callee in SUSPEND_BUILDER_NAMES) return true
                }
                p = p.parent
            }
            return false
        }

        private fun isInsideNestedLambda(node: UElement, boundary: UElement): Boolean {
            var cur: UElement? = node.uastParent
            while (cur != null && cur != boundary) {
                if (cur is ULambdaExpression) return true
                cur = cur.uastParent
            }
            return false
        }

        private fun isWithContextNonCancellable(call: UCallExpression): Boolean =
            call.methodName == "withContext" &&
                call.valueArguments.any { "NonCancellable" in it.asSourceString() }
    }

    companion object {
        private const val STRING_FQN = "java.lang.String"
        private const val GLOBAL_SCOPE_FQN = "kotlinx.coroutines.GlobalScope"
        private val ALLOWED_IGNORED_NAMES = Regex("_|(?:ignore|expected).*")
        private val IGNORED_EXCEPTION_TYPES = setOf(
            "InterruptedException",
            "MalformedURLException",
            "NumberFormatException",
            "ParseException",
        )
        private val SUSPEND_BUILDER_NAMES = setOf(
            "launch", "async", "withContext", "coroutineScope", "supervisorScope",
            "runBlocking", "runTest", "flow", "collect", "collectLatest",
        )
        private val FORBIDDEN_IMPORTS = mapOf(
            "android.os.HandlerThread" to
                "Use the repository's shared worker dispatcher instead of spawning an ad-hoc " +
                "HandlerThread.",
            "java.util.concurrent.Executors" to
                "Use Kotlin Dispatchers or the shared worker dispatcher instead of creating " +
                "thread pools.",
            "java.util.concurrent.ThreadPoolExecutor" to
                "Use Kotlin Dispatchers or the shared worker dispatcher instead of " +
                "ThreadPoolExecutor.",
            "java.util.concurrent.ScheduledThreadPoolExecutor" to
                "Use Kotlin coroutines delay or the shared worker dispatcher instead of " +
                "ScheduledThreadPoolExecutor.",
            "java.util.concurrent.ForkJoinPool" to
                "Use Kotlin Dispatchers instead of ForkJoinPool.",
            "kotlin.concurrent.thread" to
                "Use Kotlin coroutines or the shared worker dispatcher instead of spawning raw " +
                "threads.",
            "kotlinx.coroutines.newSingleThreadContext" to
                "Use Dispatchers.IO.limitedParallelism(1) or the shared worker dispatcher instead.",
            "kotlinx.coroutines.newFixedThreadPoolContext" to
                "Use Dispatchers.IO/Default.limitedParallelism(n) instead of fixed thread pools.",
        )

        private val IMPLEMENTATION = Implementation(
            KotlinPolicyDetector::class.java,
            Scope.JAVA_FILE_SCOPE,
        )

        val FORBIDDEN_IMPORT: Issue = Issue.create(
            id = "ForbiddenImport",
            briefDescription = "Forbidden thread or executor API usage",
            explanation = "Production code must use structured Dispatchers or the shared " +
                "worker dispatcher.",
            category = Category.CORRECTNESS,
            priority = 7,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val UNSAFE_CALL_ON_NULLABLE_TYPE: Issue = Issue.create(
            id = "UnsafeCallOnNullableType",
            briefDescription = "Unsafe non-null assertion `!!` in production code",
            explanation = "Avoid `!!` in production code; use requireNotNull/checkNotNull.",
            category = Category.CORRECTNESS,
            priority = 7,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val EXPLICIT_GC_CALL: Issue = Issue.create(
            id = "ExplicitGarbageCollectionCall",
            briefDescription = "Explicit garbage collection call",
            explanation = "Avoid invoking System.gc() or Runtime.getRuntime().gc() directly.",
            category = Category.PERFORMANCE,
            priority = 6,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val AVOID_REFERENTIAL_EQUALITY: Issue = Issue.create(
            id = "AvoidReferentialEquality",
            briefDescription = "Referential equality on String",
            explanation = "Use structural equality (`==`/`!=`) instead of `===`/`!==` for String.",
            category = Category.CORRECTNESS,
            priority = 7,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val SWALLOWED_EXCEPTION: Issue = Issue.create(
            id = "SwallowedException",
            briefDescription = "Caught exception is ignored",
            explanation = "Caught exceptions must be logged, rethrown, or named `_`/`ignored*`.",
            category = Category.CORRECTNESS,
            priority = 6,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val PRINT_STACK_TRACE: Issue = Issue.create(
            id = "PrintStackTrace",
            briefDescription = "Direct Throwable.printStackTrace() call",
            explanation = "Log or propagate exceptions instead of calling printStackTrace().",
            category = Category.CORRECTNESS,
            priority = 6,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val RETURN_FROM_FINALLY: Issue = Issue.create(
            id = "ReturnFromFinally",
            briefDescription = "Return inside finally block",
            explanation = "Returning from finally silently swallows exceptions from try/catch.",
            category = Category.CORRECTNESS,
            priority = 8,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val THROWING_EXCEPTION_FROM_FINALLY: Issue = Issue.create(
            id = "ThrowingExceptionFromFinally",
            briefDescription = "Throw inside finally block",
            explanation = "Throwing directly from finally discards exceptions from try/catch.",
            category = Category.CORRECTNESS,
            priority = 8,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val GLOBAL_COROUTINE_USAGE: Issue = Issue.create(
            id = "GlobalCoroutineUsage",
            briefDescription = "Usage of GlobalScope",
            explanation = "Avoid GlobalScope; tie coroutines to a structured CoroutineScope.",
            category = Category.CORRECTNESS,
            priority = 7,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val SLEEP_INSTEAD_OF_DELAY: Issue = Issue.create(
            id = "SleepInsteadOfDelay",
            briefDescription = "Thread.sleep inside suspending context",
            explanation = "Thread.sleep blocks the dispatcher; use kotlinx.coroutines.delay.",
            category = Category.PERFORMANCE,
            priority = 7,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val SUSPEND_FUN_IN_FINALLY_SECTION: Issue = Issue.create(
            id = "SuspendFunInFinallySection",
            briefDescription = "Suspend call inside finally without NonCancellable",
            explanation = "Wrap suspending cleanup in finally with withContext(NonCancellable).",
            category = Category.CORRECTNESS,
            priority = 7,
            severity = Severity.ERROR,
            implementation = IMPLEMENTATION,
        )

        val ISSUES: List<Issue> = listOf(
            FORBIDDEN_IMPORT,
            UNSAFE_CALL_ON_NULLABLE_TYPE,
            EXPLICIT_GC_CALL,
            AVOID_REFERENTIAL_EQUALITY,
            SWALLOWED_EXCEPTION,
            PRINT_STACK_TRACE,
            RETURN_FROM_FINALLY,
            THROWING_EXCEPTION_FROM_FINALLY,
            GLOBAL_COROUTINE_USAGE,
            SLEEP_INSTEAD_OF_DELAY,
            SUSPEND_FUN_IN_FINALLY_SECTION,
        )

        private fun isTestSource(context: JavaContext): Boolean {
            val norm = context.file.path.replace('\\', '/')
            return "/src/test/" in norm || "/src/androidTest/" in norm
        }
    }
}
