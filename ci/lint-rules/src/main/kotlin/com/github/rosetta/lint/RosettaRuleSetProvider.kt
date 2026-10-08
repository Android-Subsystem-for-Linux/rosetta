package com.github.rosetta.lint

import com.google.auto.service.AutoService
import dev.detekt.api.RuleName
import dev.detekt.api.RuleSet
import dev.detekt.api.RuleSetId
import dev.detekt.api.RuleSetProvider

/** Build tooling only; never included in the APK. */
@AutoService(RuleSetProvider::class)
class RosettaRuleSetProvider : RuleSetProvider {
    override val ruleSetId = RuleSetId("rosetta")

    override fun instance() =
        RuleSet(ruleSetId, mapOf(RuleName("SingleTopLevelType") to ::SingleTopLevelType))
}
