package com.github.rosetta.workers

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

class SharedSchemaTest {
    @Test
    fun sharedSchemaSplitsIntoTheSameStatementsAsTheGoReader() {
        // 单元测试以模块目录为工作目录;schema 位于 core 的 assets 源目录。
        val schema = File("../core/assets/files/schema/shared.sql").readText()
        val names = RosettaDatabase.statements(schema).map {
            Regex("""^CREATE (?:TABLE|INDEX) IF NOT EXISTS (\w+)""").find(it)!!.groupValues[1]
        }
        assertEquals(
            listOf(
                "native_cache_objects",
                "native_cache_objects_lru",
                "native_cache_objects_global_lru",
                "file_inodes",
                "file_xattrs",
            ),
            names,
        )
    }

    @Test
    fun commentLinesAndBlankStatementsAreDropped() {
        val statements = RosettaDatabase.statements(
            "-- head; with semicolon\nCREATE TABLE a (x);\n\n  -- note\nCREATE INDEX b ON a (x);\n",
        )
        assertEquals(listOf("CREATE TABLE a (x)", "CREATE INDEX b ON a (x)"), statements)
    }
}
