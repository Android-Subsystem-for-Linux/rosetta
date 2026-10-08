package com.github.rosetta.lint

import dev.detekt.api.Config
import dev.detekt.test.utils.compileContentForTest
import kotlin.test.Test
import kotlin.test.assertEquals
import org.jetbrains.kotlin.config.LanguageVersionSettingsImpl

class SingleTopLevelTypeTest {
    @Test
    fun rejectsMultipleTopLevelTypes() {
        assertEquals(1, findings("class Example; enum class Role { EXECUTOR, PROBE }"))
    }

    @Test
    fun acceptsNestedImplementationAndIgnoresCommentsAndStrings() {
        val source = """
            class Example {
                private class Implementation
                val text = "class Phantom"
                /* class CommentOnly */
            }
        """.trimIndent()
        assertEquals(0, findings(source))
    }

    @Test
    fun rejectsMismatchedFilenameAndTopLevelAliases() {
        assertEquals(1, findings("class WrongName"))
        assertEquals(1, findings("class Example; typealias Alias = Example"))
    }

    private fun findings(source: String): Int = SingleTopLevelType(Config.empty).visitFile(
        compileContentForTest(source, "Example.kt"),
        LanguageVersionSettingsImpl.DEFAULT,
    ).size
}
