package com.github.asl.sys.display

import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway
import com.github.asl.parcel.display.DisplayState

@BinderService
interface DisplaySessionListener {
    @Oneway
    fun onStateChanged(state: DisplayState)

    @Oneway
    fun onClipboardChanged(mimeType: String, data: ByteArray)

    @Oneway
    fun onManualImeToggle(show: Boolean)
}
