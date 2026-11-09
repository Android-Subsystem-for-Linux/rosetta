package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import java.io.IOException

/** Owns the three pipes shared by foreground forwarding and detached consumption. */
internal class RunscPipes : AutoCloseable {
    private val descriptors: Array<ParcelFileDescriptor?>
    val input: ParcelFileDescriptor.AutoCloseOutputStream
    val outputs: List<ParcelFileDescriptor.AutoCloseInputStream>

    init {
        val opened = mutableListOf<ParcelFileDescriptor>()
        try {
            val stdin = ParcelFileDescriptor.createPipe().also { opened.addAll(it) }
            val stdout = ParcelFileDescriptor.createPipe().also { opened.addAll(it) }
            val stderr = ParcelFileDescriptor.createPipe().also { opened.addAll(it) }
            descriptors = arrayOf(stdin[0], stdout[1], stderr[1])
            input = ParcelFileDescriptor.AutoCloseOutputStream(stdin[1])
            outputs = listOf(stdout[0], stderr[0]).map {
                ParcelFileDescriptor.AutoCloseInputStream(it)
            }
        } catch (error: IOException) {
            opened.forEach { runCatching { it.close() } }
            throw error
        }
    }

    fun <T> handoff(action: (Array<ParcelFileDescriptor?>) -> T): T = try {
        action(descriptors)
    } finally {
        closeDescriptors()
    }

    fun closeDescriptors() {
        descriptors.forEach { runCatching { it?.close() } }
    }

    override fun close() {
        closeDescriptors()
        runCatching { input.close() }
        outputs.forEach { runCatching { it.close() } }
    }
}
