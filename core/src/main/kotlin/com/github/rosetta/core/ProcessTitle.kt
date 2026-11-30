package com.github.rosetta.core

import android.os.Process
import android.util.Log
import com.sun.jna.Pointer
import java.io.File

/**
 * Linux process display names, independent of the immutable AMS component identity.
 */
internal object ProcessTitle {
    private const val TAG = "RosettaProcessTitle"
    private const val COMM_LIMIT = 15

    // /proc/self/stat fields 48 and 49 describe the original writable argv
    // area. Field 2 is parenthesized and may itself contain whitespace or ')'.
    private val argv by lazy {
        val stat = File("/proc/self/stat").readText()
        val fields = stat.substring(stat.lastIndexOf(')') + 1).trim().split(Regex("\\s+"))
        val start = fields[45].toLong()
        val end = fields[46].toLong()
        require(start > 0 && end > start) { "Invalid argv range: $start..$end" }
        start to (end - start)
    }

    @Synchronized
    fun set(name: ByteArray): Boolean {
        val end = name.indexOf(0.toByte()).let { if (it < 0) name.size else it }
        val title = name.copyOf(minOf(end, COMM_LIMIT))
        // prctl(PR_SET_NAME) would rename this coroutine/control thread.
        // procfs permits renaming the thread-group leader from another thread.
        val commSet = runCatching {
            File("/proc/self/task/${Process.myPid()}/comm").writeBytes(title + byteArrayOf(0))
        }.onFailure { Log.w(TAG, "Cannot update process comm", it) }.isSuccess
        val argvSet = runCatching {
            val (start, capacity) = argv
            require(capacity > title.size.toLong()) { "Process title exceeds argv capacity: $capacity" }
            val pointer = Pointer(start)
            pointer.setMemory(0L, capacity, 0.toByte())
            pointer.write(0L, title, 0, title.size)
        }.onFailure { Log.w(TAG, "Cannot update process argv", it) }.isSuccess
        return commSet && argvSet
    }
}
