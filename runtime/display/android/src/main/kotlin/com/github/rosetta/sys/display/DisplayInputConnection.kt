package com.github.rosetta.sys.display

import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo

/**
 * Android IME [BaseInputConnection] forwarding preedit, commit, and surrounding-text edits to
 * `zwp_text_input_v3` via [IDisplay] without requiring a custom Android [View] subclass.
 */
class DisplayInputConnection(targetView: View, private val sink: Sink) :
    BaseInputConnection(targetView, false) {
    interface Sink {
        val isGuestImeActive: Boolean
        val hasStickyModifiers: Boolean get() = false

        fun sendImeCommit(
            preeditText: String,
            commitText: String,
            clearPreedit: Boolean,
            deleteBefore: Int,
            deleteAfter: Int,
        )

        fun sendAsciiFallback(text: CharSequence)

        fun sendKeyEvent(event: KeyEvent): Boolean
    }

    private var hasPreedit = false

    override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
        val preedit = text?.toString().orEmpty()
        hasPreedit = preedit.isNotEmpty()
        sink.sendImeCommit(
            preeditText = preedit,
            commitText = "",
            clearPreedit = preedit.isEmpty(),
            deleteBefore = 0,
            deleteAfter = 0,
        )
        return true
    }

    override fun finishComposingText(): Boolean {
        if (hasPreedit) {
            hasPreedit = false
            sink.sendImeCommit("", "", clearPreedit = true, deleteBefore = 0, deleteAfter = 0)
        }
        return true
    }

    override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
        val committed = text?.toString().orEmpty()
        val clearing = hasPreedit
        hasPreedit = false
        if (committed.isEmpty()) {
            if (clearing) {
                sink.sendImeCommit("", "", clearPreedit = true, deleteBefore = 0, deleteAfter = 0)
            }
            return true
        }
        val asciiOnly = committed.all { it.code <= 0x7f }
        if (sink.hasStickyModifiers && asciiOnly) {
            sink.sendAsciiFallback(committed)
        } else if (sink.isGuestImeActive || !asciiOnly) {
            sink.sendImeCommit(
                preeditText = "",
                commitText = committed,
                clearPreedit = true,
                deleteBefore = 0,
                deleteAfter = 0,
            )
        } else {
            sink.sendAsciiFallback(committed)
        }
        return true
    }

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
        val before = beforeLength.coerceAtLeast(0)
        val after = afterLength.coerceAtLeast(0)
        if (before == 0 && after == 0) return true
        if (sink.isGuestImeActive) {
            sink.sendImeCommit(
                "",
                "",
                clearPreedit = false,
                deleteBefore = before,
                deleteAfter = after,
            )
        } else {
            repeat(before) {
                sink.sendKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL))
                sink.sendKeyEvent(KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DEL))
            }
        }
        return true
    }

    override fun sendKeyEvent(event: KeyEvent): Boolean =
        sink.sendKeyEvent(event) || super.sendKeyEvent(event)

    companion object {
        // Wayland zwp_text_input_v3 content_purpose values.
        private const val PURPOSE_DIGITS = 2
        private const val PURPOSE_NUMBER = 3
        private const val PURPOSE_PHONE = 4
        private const val PURPOSE_URL = 5
        private const val PURPOSE_EMAIL = 6
        private const val PURPOSE_PASSWORD = 9
        private const val PURPOSE_PIN = 10

        fun configureEditorInfo(outAttrs: EditorInfo, contentPurpose: Int = 0) {
            outAttrs.inputType = when (contentPurpose) {
                PURPOSE_DIGITS -> InputType.TYPE_CLASS_NUMBER

                PURPOSE_NUMBER -> InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL

                PURPOSE_PHONE -> InputType.TYPE_CLASS_PHONE

                PURPOSE_URL -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI

                PURPOSE_EMAIL ->
                    InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS

                PURPOSE_PASSWORD ->
                    InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD

                PURPOSE_PIN ->
                    InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD

                else -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            }
            outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN or
                EditorInfo.IME_FLAG_NO_EXTRACT_UI or
                EditorInfo.IME_ACTION_NONE
        }
    }
}
