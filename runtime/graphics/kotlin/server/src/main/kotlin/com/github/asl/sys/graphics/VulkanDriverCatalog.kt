package com.github.asl.sys.graphics

import com.github.asl.foundation.io.ZstdBundle

/** Built-in Vulkan driver metadata, spec validation, and advisory SoC recommendations. */
object VulkanDriverCatalog {
    const val SYSTEM_ID = "system"
    const val BUILTIN_PREFIX = "builtin:"
    const val CUSTOM_PREFIX = "custom:"
    const val DEFAULT_MIN_API = 29
    const val MAX_IMPORT_BYTES = 128L * 1024 * 1024
    const val MAX_ZIP_ENTRIES = 16

    /**
     * Candidate ICD entry symbols accepted when inspecting Vulkan driver shared libraries.
     * Turnip exports `HMI`, whereas PanVK and RADV Xclipse export both
     * `vk_icdGetInstanceProcAddr` and `HMI`; at least one must be exported.
     */
    val ICD_EXPORT_CANDIDATES: List<String> = listOf("vk_icdGetInstanceProcAddr", "HMI")

    enum class Kind {
        SYSTEM,
        BUILTIN,
        CUSTOM,
    }

    data class BuiltinSpec(
        val id: String,
        val bundle: ZstdBundle,
        val libraryName: String,
        val name: String,
        val version: String,
        val vendor: String,
        val license: String,
        val description: String,
        val minApi: Int,
        val sizeBytes: Long,
        val pageAligned16K: Boolean,
    )

    val BUILTINS: List<BuiltinSpec> = listOf(
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}turnip",
            bundle = TurnipZstdBundle.Spec,
            libraryName = "libvulkan_freedreno.so",
            name = "Mesa Turnip (Adreno 6xx / 7xx / 8xx)",
            version = "26.3.0-faux123-1.3.1",
            vendor = "Qualcomm (Mesa Turnip / faux123)",
            license = "MIT",
            description = "Open-source Freedreno Turnip Vulkan driver for Adreno 6xx/7xx/8xx GPUs",
            minApi = 30,
            sizeBytes = 14_312_904L,
            pageAligned16K = true,
        ),
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}panvk",
            bundle = PanvkZstdBundle.Spec,
            libraryName = "libvulkan_panfrost.so",
            name = "Mesa PanVK (Arm Mali)",
            version = "27.0.0",
            vendor = "Arm Mali (Mesa PanVK)",
            license = "MIT",
            description = "Open-source PanVK Vulkan driver for Arm Mali v6–v14 (mali_kbase) GPUs",
            minApi = 29,
            sizeBytes = 31_221_680L,
            pageAligned16K = true,
        ),
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}panvk-bifrost",
            bundle = PanvkZstdBundle.Spec,
            libraryName = "libvulkan_panfrost_bifrost.so",
            name = "Mesa PanVK Bifrost (Arm Mali G76 / G72 / G52)",
            version = "1.0.004",
            vendor = "Arm Mali (Mesa PanVK / soulexit)",
            license = "MIT",
            description = "Open-source PanVK driver for Arm Mali Bifrost (mali_kbase JM) GPUs",
            minApi = 29,
            sizeBytes = 27_937_304L,
            pageAligned16K = true,
        ),
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}radv-xclipse",
            bundle = RadvZstdBundle.Spec,
            libraryName = "vulkan.radeon.so",
            name = "Mesa RADV (Exynos Xclipse)",
            version = "27.0.0-1.9.5",
            vendor = "Samsung Exynos (Mesa RADV / JimVulkan)",
            license = "MIT",
            description = "Open-source RADV Vulkan driver for Samsung Exynos Xclipse (sgpu) GPUs",
            minApi = 30,
            sizeBytes = 19_600_008L,
            pageAligned16K = true,
        ),
    )

    private val BUILTINS_BY_ID: Map<String, BuiltinSpec> = BUILTINS.associateBy { it.id }
    private val BUILTIN_ID_REGEX = Regex("^[a-z0-9][a-z0-9-]{0,63}$")
    private val CUSTOM_ID_HEX_REGEX = Regex("^[0-9a-f]{16}$")
    private val QUALCOMM_REGEX = Regex("""\b(?:(?:SM|QCM|QCS|SDM)\d|QCOM|QUALCOMM)""")
    private val EXYNOS_XCLIPSE_REGEX = Regex(
        """\b(?:(?:S5E|ERD)(?:99(?:25|45|55|65)|88(?:45|55|65))|""" +
            """EXYNOS\s?(?:2(?:200|400E?|500|600)|1[4-6]80))\b""",
    )
    private val MALI_BIFROST_REGEX = Regex(
        """\b(?:KIRIN\s?(?:970|980|990|810)|""" +
            """EXYNOS\s?(?:9810|9820|9825|9610|9611)|MT67(?:69|85))\b""",
    )
    private val MALI_REGEX = Regex("""\b(?:MT\d|EXYNOS|TENSOR|KIRIN)""")

    fun findBuiltin(driverId: String): BuiltinSpec? = BUILTINS_BY_ID[driverId]

    /**
     * Validates a `dev.asl.graphics.vulkan-driver` spec matching Go's `validateVulkanDriverSpec`.
     */
    fun isValidSpec(spec: String): Boolean {
        if (spec.isEmpty() || spec.indexOf('\u0000') >= 0) return false
        if (spec == SYSTEM_ID) return true
        if (spec.startsWith(BUILTIN_PREFIX)) {
            return BUILTIN_ID_REGEX.matches(spec.removePrefix(BUILTIN_PREFIX))
        }
        if (spec.startsWith(CUSTOM_PREFIX)) {
            return CUSTOM_ID_HEX_REGEX.matches(spec.removePrefix(CUSTOM_PREFIX))
        }
        return isValidAbsoluteFilePath(spec)
    }

    fun isValidCustomId(driverId: String): Boolean = driverId.startsWith(CUSTOM_PREFIX) &&
        CUSTOM_ID_HEX_REGEX.matches(driverId.removePrefix(CUSTOM_PREFIX))

    fun isValidAbsoluteFilePath(path: String): Boolean {
        if (path.isEmpty() || path.indexOf('\u0000') >= 0) return false
        if (!path.startsWith('/') || path.endsWith('/')) return false
        val parts = path.split('/')
        if (parts.any { it == ".." }) return false
        val last = parts.last()
        return last.isNotEmpty() && last != "."
    }

    /**
     * Returns an advisory built-in driver ID for the device SoC, or `null` when unrecognized.
     * Recommendations are UI hints only and never restrict manual driver selection.
     */
    fun recommendedBuiltinId(socModel: String, hardware: String, board: String): String? {
        val combined = listOf(socModel, hardware, board)
            .map { it.trim().uppercase() }
            .filter { it.isNotEmpty() }
            .joinToString(" ")
        if (combined.isEmpty()) return null
        return when {
            QUALCOMM_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}turnip"
            EXYNOS_XCLIPSE_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}radv-xclipse"
            MALI_BIFROST_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}panvk-bifrost"
            MALI_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}panvk"
            else -> null
        }
    }
}
