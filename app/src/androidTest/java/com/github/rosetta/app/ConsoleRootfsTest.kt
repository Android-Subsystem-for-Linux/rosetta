package com.github.rosetta.app

import android.app.Application
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The console prepares its example rootfs and runs applets through the normal container path. */
class ConsoleRootfsTest {
    @Test
    fun consoleRunsAppletsAfterPreparingExampleRootfs() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext
            as Application
        val viewModel = withContext(Dispatchers.Main) { MainViewModel(app) }
        withContext(Dispatchers.Main) { viewModel.bindSupervisor() }
        withTimeout(30.seconds) { viewModel.ui.first { it.bound } }

        val applets = listOf(
            listOf("uname", "-m"),
            listOf("id"),
            listOf("echo", "hello from shim"),
            listOf("ls", "/etc"),
            listOf("sh", "-c", "echo nested && id"),
        )
        for (applet in applets) {
            withContext(Dispatchers.Main) { viewModel.runApplet(applet) }
            val state = withTimeout(60.seconds) { viewModel.ui.first { it.lastExit != null } }
            assertEquals(state.output, 0, state.lastExit)
        }
        withContext(Dispatchers.Main) { viewModel.runCommand("echo custom && id") }
        val command = withTimeout(60.seconds) { viewModel.ui.first { it.lastExit != null } }
        assertEquals(command.output, 0, command.lastExit)
        assertTrue(command.output.contains("custom"))

        val root = RootfsManager.location(app)
        assertTrue(File(root, "bin/busybox").canExecute())
        assertTrue(File(root, "bin/id").isFile)
        assertTrue(File(root, "etc/hostname").isFile)
        assertTrue(viewModel.ui.value.output.contains("aarch64"))
    }
}
