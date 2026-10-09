package com.github.rosetta.lint

import com.android.tools.lint.client.api.IssueRegistry
import com.android.tools.lint.client.api.Vendor
import com.android.tools.lint.detector.api.CURRENT_API
import com.android.tools.lint.detector.api.Issue

class RosettaIssueRegistry : IssueRegistry() {
    override val api: Int = CURRENT_API
    override val minApi: Int = CURRENT_API
    override val vendor = Vendor(vendorName = "Rosetta", identifier = "com.github.rosetta")
    override val issues: List<Issue> = listOf(DurationOverloadDetector.ISSUE)
}
