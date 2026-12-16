package buildtools.common

import java.io.File
import java.nio.file.Path

/**
 * Shared CLI flag parser for JVM build bridges.
 * Parses `--flag value` options and declared bare `--switch` flags, rejecting unknown
 * flags and missing values.
 */
class ArgParser private constructor(
    private val values: Map<String, List<String>>,
    private val switches: Set<String>,
) {
    private val consumed = HashSet<String>()

    fun string(flag: String, default: String): String = optionalString(flag) ?: default

    fun strings(flag: String): List<String> {
        consumed += flag
        return values[flag].orEmpty()
    }

    fun int(flag: String, default: Int): Int = optionalString(flag)?.toInt() ?: default

    fun boolean(flag: String, default: Boolean): Boolean =
        optionalString(flag)?.toBooleanStrict() ?: default

    fun hasSwitch(flag: String): Boolean {
        consumed += flag
        return flag in switches
    }

    fun path(flag: String, absolute: Boolean = false): Path? =
        optionalString(flag)?.let { toPath(it, absolute) }

    fun requirePath(flag: String, absolute: Boolean = false): Path =
        requireNotNull(path(flag, absolute)) { "Missing $flag" }

    fun paths(flag: String, absolute: Boolean = false): List<Path> =
        strings(flag).map { toPath(it, absolute) }

    fun files(flag: String): List<File> = strings(flag).map(::File)

    fun keyValues(flag: String): Map<String, String> = LinkedHashMap<String, String>().apply {
        for ((k, v) in pairs(flag)) {
            this[k] = v
        }
    }

    fun keyPaths(flag: String): Map<String, Path> = LinkedHashMap<String, Path>().apply {
        for ((k, v) in pairs(flag)) {
            this[k] = Path.of(v)
        }
    }

    fun keyPathPairs(flag: String): List<Pair<String, Path>> =
        pairs(flag).map { (k, v) -> k to Path.of(v) }

    fun requireAllConsumed() {
        val unknown = (values.keys + switches).firstOrNull { it !in consumed }
        check(unknown == null) { "Unknown flag: $unknown" }
    }

    private fun optionalString(flag: String): String? {
        consumed += flag
        return values[flag]?.lastOrNull()
    }

    private fun pairs(flag: String): List<Pair<String, String>> = strings(flag).map { kv ->
        val eq = kv.indexOf('=')
        require(eq >= 0) { "Invalid $flag: $kv" }
        kv.substring(0, eq) to kv.substring(eq + 1)
    }

    private fun toPath(raw: String, absolute: Boolean): Path =
        Path.of(raw).let { if (absolute) it.toAbsolutePath() else it }

    companion object {
        fun parse(args: List<String>, switches: Set<String> = emptySet()): ArgParser {
            val values = LinkedHashMap<String, MutableList<String>>()
            val seenSwitches = LinkedHashSet<String>()
            var i = 0
            while (i < args.size) {
                val flag = args[i]
                require(flag.startsWith("--")) { "Unknown flag: $flag" }
                if (flag in switches) {
                    seenSwitches += flag
                    i++
                } else {
                    require(i + 1 < args.size) { "Missing value for flag: $flag" }
                    values.computeIfAbsent(flag) { mutableListOf() }.add(args[i + 1])
                    i += 2
                }
            }
            return ArgParser(values, seenSwitches)
        }

        fun parse(rawArgs: Array<String>, switches: Set<String> = emptySet()): ArgParser =
            parse(BridgeSupport.expandArgs(rawArgs), switches)
    }
}
