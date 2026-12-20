package com.github.asl.gobind

import go.Seq
import org.junit.Assert.assertThrows
import org.junit.Test

class SeqLoadTest {
    @Test
    fun touchBeforeLoadThrowsIllegalState() {
        assertThrows(IllegalStateException::class.java) {
            Seq.touch()
        }
    }

    @Test
    fun loadWithEmptyLibraryNameThrowsIllegalArgument() {
        assertThrows(IllegalArgumentException::class.java) {
            Seq.load("")
        }
    }

    @Test
    fun loadWithNullLibraryNameThrowsIllegalArgument() {
        assertThrows(IllegalArgumentException::class.java) {
            Seq.load(null)
        }
    }
}
