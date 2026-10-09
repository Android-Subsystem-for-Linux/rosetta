package com.github.rosetta.lint

import com.android.tools.lint.detector.api.Category
import com.android.tools.lint.detector.api.Detector
import com.android.tools.lint.detector.api.Implementation
import com.android.tools.lint.detector.api.Issue
import com.android.tools.lint.detector.api.JavaContext
import com.android.tools.lint.detector.api.Scope
import com.android.tools.lint.detector.api.Severity
import com.android.tools.lint.detector.api.SourceCodeScanner
import com.intellij.psi.PsiMethod
import org.jetbrains.kotlin.analysis.api.analyze
import org.jetbrains.kotlin.name.StandardClassIds
import org.jetbrains.kotlin.psi.KtExpression
import org.jetbrains.uast.UCallExpression

class DurationOverloadDetector :
    Detector(),
    SourceCodeScanner {
    override fun getApplicableMethodNames(): List<String> = METHODS

    override fun visitMethodCall(context: JavaContext, node: UCallExpression, method: PsiMethod) {
        if (method.name !in METHODS || method.containingClass?.qualifiedName !in OWNERS) return
        if (method.parameterList.parameters.firstOrNull()?.type?.canonicalText != "long") return
        val argument = node.getArgumentForParameter(0)?.sourcePsi as? KtExpression
        // Duration is a value class whose JVM representation is also long.
        if (argument != null && !analyze(argument) {
                argument.expressionType?.isSubtypeOf(StandardClassIds.Long) == true
            }
        ) {
            return
        }
        context.report(
            ISSUE,
            node,
            context.getNameLocation(node),
            "Use kotlin.time.Duration instead of the legacy Long overload of ${method.name}.",
        )
    }

    companion object {
        private val METHODS = listOf("delay", "withTimeout", "withTimeoutOrNull")
        private val OWNERS = setOf("kotlinx.coroutines.DelayKt", "kotlinx.coroutines.TimeoutKt")
        val ISSUE = Issue.create(
            id = "LegacyCoroutineDuration",
            briefDescription = "Legacy coroutine timeout overload",
            explanation = "Use kotlin.time.Duration for coroutine delays and timeouts " +
                "so the unit is explicit.",
            category = Category.CORRECTNESS,
            priority = 6,
            severity = Severity.WARNING,
            implementation = Implementation(
                DurationOverloadDetector::class.java,
                Scope.JAVA_FILE_SCOPE,
            ),
        )
    }
}
