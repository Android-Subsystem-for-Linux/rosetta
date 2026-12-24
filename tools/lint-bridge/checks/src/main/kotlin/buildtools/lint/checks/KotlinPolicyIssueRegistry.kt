package buildtools.lint.checks

import com.android.tools.lint.client.api.IssueRegistry
import com.android.tools.lint.client.api.Vendor
import com.android.tools.lint.detector.api.CURRENT_API
import com.android.tools.lint.detector.api.Issue

/** Registers repository-wide custom Kotlin policy checks for Android Lint. */
class KotlinPolicyIssueRegistry : IssueRegistry() {
    override val issues: List<Issue> = KotlinPolicyDetector.ISSUES

    override val api: Int = CURRENT_API

    override val minApi: Int = 14

    override val vendor: Vendor = Vendor(
        vendorName = "buildtools",
        identifier = "buildtools.lint.checks",
    )
}
