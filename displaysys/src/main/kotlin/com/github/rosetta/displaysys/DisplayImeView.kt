package com.github.rosetta.displaysys

import android.content.Context
import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager

/**
 * Transparent focusable view hosting Android's soft keyboard / CJK IME [InputConnection] and
 * forwarding preedit, commit, and surrounding-text edits to `zwp_text_input_v3` via [IDisplay].
 */
class DisplayImeView(context: Context) : View(context) {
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

    var sink: Sink? = null

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun showSoftKeyboard() {
        requestFocus()
        val imm = context.getSystemService(InputMethodManager::class.java) ?: return
        imm.showSoftInput(this, 0)
    }

    fun hideSoftKeyboard() {
        val imm = context.getSystemService(InputMethodManager::class.java) ?: return
        imm.hideSoftInputFromWindow(windowToken, 0)
    }

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_ACTION_NONE
        return Connection()
    }

    private inner class Connection : BaseInputConnection(this@DisplayImeView, false) {
        private var hasPreedit = false

        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val s = sink ?: return true
            val preedit = text?.toString().orEmpty()
            hasPreedit = preedit.isNotEmpty()
            s.sendImeCommit(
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
                sink?.sendImeCommit("", "", clearPreedit = true, deleteBefore = 0, deleteAfter = 0)
            }
            return true
        }

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val s = sink ?: return true
            val committed = text?.toString().orEmpty()
            val clearing = hasPreedit
            hasPreedit = false
            if (committed.isEmpty()) {
                if (clearing) {
                    s.sendImeCommit("", "", clearPreedit = true, deleteBefore = 0, deleteAfter = 0)
                }
                return true
            }
            val asciiOnly = committed.all { it.code <= 0x7f }
            if (s.hasStickyModifiers && asciiOnly) {
                s.sendAsciiFallback(committed)
            } else if (s.isGuestImeActive || !asciiOnly) {
                s.sendImeCommit(
                    preeditText = "",
                    commitText = committed,
                    clearPreedit = true,
                    deleteBefore = 0,
                    deleteAfter = 0,
                )
            } else {
                s.sendAsciiFallback(committed)
            }
            return true
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            val s = sink ?: return true
            val before = beforeLength.coerceAtLeast(0)
            val after = afterLength.coerceAtLeast(0)
            if (before == 0 && after == 0) return true
            if (s.isGuestImeActive) {
                s.sendImeCommit(
                    "",
                    "",
                    clearPreedit = false,
                    deleteBefore = before,
                    deleteAfter = after,
                )
            } else {
                repeat(before) {
                    s.sendKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL))
                    s.sendKeyEvent(KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DEL))
                }
            }
            return true
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean =
            sink?.sendKeyEvent(event) ?: super.sendKeyEvent(event)
    }
}
