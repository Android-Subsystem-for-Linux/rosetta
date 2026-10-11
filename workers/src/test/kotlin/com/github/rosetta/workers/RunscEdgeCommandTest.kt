package com.github.rosetta.workers

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class RunscEdgeCommandTest {
    private fun parse(vararg argv: String) = RunscEdge.parseCommand(listOf("runsc", *argv))

    @Test
    fun valuedGlobalFlagsAreSkippedBeforeTheSubcommand() {
        val command =
            parse("-platform", "rosetta", "-network", "none", "run", "--bundle", "/b", "c")
        assertEquals("run", command.name)
        assertEquals("", command.bundle)
        assertEquals(listOf("--bundle", "/b", "c"), command.args)
    }

    @Test
    fun booleanGlobalFlagDoesNotConsumeTheSubcommand() {
        val command = parse("-debug", "state", "c")
        assertEquals("state", command.name)
        assertEquals(listOf("c"), command.args)
    }

    @Test
    fun globalBundleAcceptsSeparateAndInlineForms() {
        assertEquals("/x", parse("--bundle=/x", "state", "c").bundle)
        assertEquals("/x", parse("-bundle=/x", "state", "c").bundle)
        assertEquals("/x", parse("-b", "/x", "list").bundle)
        assertEquals("list", parse("-b", "/x", "list").name)
    }

    @Test
    fun missingSubcommandOrBundlePathIsRejected() {
        assertThrows(IllegalArgumentException::class.java) { parse("-network", "none") }
        assertThrows(IllegalArgumentException::class.java) { parse("--bundle") }
    }
}
