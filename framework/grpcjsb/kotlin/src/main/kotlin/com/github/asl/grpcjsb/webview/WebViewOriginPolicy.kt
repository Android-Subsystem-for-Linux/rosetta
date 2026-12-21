package com.github.asl.grpcjsb.webview

import android.net.Uri
import java.net.URI
import java.util.Locale

/**
 * Origin allowlist compatible with AndroidX WebKit origin rules (`*`, exact `scheme://host[:port]`,
 * and wildcard subdomain rules using `*.host`), providing both [rules] for `WebViewCompat` APIs
 * and consistent URI matching for legacy `@JavascriptInterface` and HTML fallback interception.
 */
class WebViewOriginPolicy private constructor(
    val rules: Set<String>,
    private val matchers: List<Rule>,
) {
    private sealed interface Rule {
        fun matches(scheme: String, host: String, effectivePort: Int): Boolean

        data object AllowAll : Rule {
            override fun matches(scheme: String, host: String, effectivePort: Int): Boolean = true
        }

        data class Exact(val scheme: String, val host: String, val port: Int) : Rule {
            override fun matches(scheme: String, host: String, effectivePort: Int): Boolean =
                this.scheme == scheme && this.host == host && this.port == effectivePort
        }

        data class WildcardSubdomain(val scheme: String, val suffix: String, val port: Int) :
            Rule {
            override fun matches(scheme: String, host: String, effectivePort: Int): Boolean =
                this.scheme == scheme &&
                    this.port == effectivePort &&
                    host.length > suffix.length &&
                    host.endsWith(suffix)
        }
    }

    fun matches(uri: Uri): Boolean = matches(uri.scheme, uri.host, uri.port)

    fun matches(scheme: String?, host: String?, port: Int): Boolean {
        val normScheme = scheme?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() } ?: return false
        val normHost = host?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() } ?: return false
        val effectivePort = normalizePort(normScheme, port)
        return matchers.any { it.matches(normScheme, normHost, effectivePort) }
    }

    companion object {
        fun of(vararg rules: String): WebViewOriginPolicy = fromRules(rules.toSet())

        fun fromRules(rules: Set<String>): WebViewOriginPolicy {
            require(rules.isNotEmpty()) { "WebViewOriginPolicy requires at least one origin rule" }
            val normalizedRules = LinkedHashSet<String>(rules.size)
            val compiled = ArrayList<Rule>(rules.size)
            for (raw in rules) {
                val trimmed = raw.trim()
                require(trimmed.isNotEmpty()) { "Origin rule must not be blank" }
                normalizedRules += trimmed
                compiled += parseRule(trimmed)
            }
            return WebViewOriginPolicy(normalizedRules, compiled)
        }

        private fun parseRule(rule: String): Rule {
            if (rule == "*") return Rule.AllowAll
            val schemeSep = rule.indexOf("://")
            require(schemeSep > 0) { "Invalid origin rule (missing scheme://): $rule" }
            val scheme = rule.substring(0, schemeSep).lowercase(Locale.ROOT)
            val rest = rule.substring(schemeSep + 3)
            require(!rest.contains('/') && !rest.contains('?') && !rest.contains('#')) {
                "Origin rule must not contain path, query, or fragment: $rule"
            }
            if (rest.startsWith("*.")) {
                val hostPort = rest.removePrefix("*.")
                val parsed = URI("$scheme://$hostPort")
                val host = parsed.host?.lowercase(Locale.ROOT)
                    ?: throw IllegalArgumentException("Invalid wildcard host in rule: $rule")
                val port = normalizePort(scheme, parsed.port)
                return Rule.WildcardSubdomain(scheme, ".$host", port)
            }
            val parsed = URI(rule)
            val host = parsed.host?.lowercase(Locale.ROOT)
                ?: throw IllegalArgumentException("Invalid host in origin rule: $rule")
            val port = normalizePort(scheme, parsed.port)
            return Rule.Exact(scheme, host, port)
        }

        private fun normalizePort(scheme: String, port: Int): Int = when {
            port > 0 -> port
            scheme == "http" -> 80
            scheme == "https" -> 443
            else -> -1
        }
    }
}
