package com.github.rosetta.sys.display

import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.binder.annotations.Oneway

@BinderService
interface DisplaySessionListener {
    @Oneway
    fun onStateChanged(state: DisplayState)

    @Oneway
    fun onClipboardChanged(mimeType: String, data: ByteArray)

    @Oneway
    fun onManualImeToggle(show: Boolean)
}
