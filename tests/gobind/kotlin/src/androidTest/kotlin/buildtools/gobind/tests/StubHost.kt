package buildtools.gobind.tests

import buildtools.gobind.sample.sample.Box
import buildtools.gobind.sample.sample.ExecSession
import buildtools.gobind.sample.sample.ExecSessionListener
import buildtools.gobind.sample.sample.Host
import buildtools.gobind.sample.sample.RichRecord

/** Shared configurable [Host] stub for gobind end-to-end JNA tests. */
internal open class StubHost(
    private val onExec: suspend (String, ExecSessionListener) -> ExecSession = { _, _ ->
        error("unexpected exec")
    },
    private val onRecord: suspend (RichRecord) -> RichRecord = { it },
    private val onBox: (Box) -> Box = { it },
    private val onReturnString: (Int) -> String = { "" },
    private val onVoidNotice: (String) -> Unit = { msg ->
        if (msg == "throw-check") {
            throw IllegalStateException("sync void boom")
        }
    },
    private val onHold: suspend (String) -> Long = { 0L },
    private val onRaceSuccess: suspend () -> Long = { 0L },
    private val onThrowBeforeSuspend: suspend () -> Long = { 0L },
) : Host {
    override suspend fun exec(cmd: String, listener: ExecSessionListener): ExecSession =
        onExec(cmd, listener)

    override suspend fun roundTripRecord(rec: RichRecord): RichRecord = onRecord(rec)

    override suspend fun echoBox(box: Box): Box = onBox(box)

    override fun syncEchoBox(box: Box): Box = onBox(box)

    override fun syncVoidNotice(msg: String) = onVoidNotice(msg)

    override fun syncReturnString(size: Int): String = onReturnString(size)

    override fun syncReentrantStep(depth: Int): Long = 0L

    override suspend fun holdUntilCancel(token: String): Long = onHold(token)

    override suspend fun raceSuccessOnCancel(): Long = onRaceSuccess()

    override suspend fun throwBeforeSuspend(): Long = onThrowBeforeSuspend()
}
