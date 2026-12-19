package buildtools.lint.rules

import dev.detekt.api.RuleName
import dev.detekt.api.RuleSet
import dev.detekt.api.RuleSetId
import dev.detekt.api.RuleSetProvider

/**
 * Minimal Detekt 2.0 rule set bridging IntelliJ / Android Studio's
 * `SuspiciousImplicitCoroutineScopeReceiverAccess` inspection into headless CLI / RBE analysis.
 */
class CoroutineIdeRuleSetProvider : RuleSetProvider {
    override val ruleSetId: RuleSetId = RuleSetId("coroutines-ide")

    override fun instance(): RuleSet = RuleSet(
        ruleSetId,
        mapOf(
            RuleName("SuspiciousImplicitCoroutineScopeReceiverAccess") to
                ::SuspiciousImplicitCoroutineScopeReceiverAccess,
        ),
    )
}
