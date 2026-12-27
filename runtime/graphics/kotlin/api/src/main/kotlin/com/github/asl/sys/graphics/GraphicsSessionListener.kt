package com.github.asl.sys.graphics

import com.github.asl.binder.annotations.BinderService
import com.github.asl.binder.annotations.Oneway
import com.github.asl.parcel.graphics.DisplayState

@BinderService
interface GraphicsSessionListener {
    @Oneway
    fun onStateChanged(state: DisplayState)

    @Oneway
    fun onClipboardChanged(mimeType: String, data: ByteArray)

    @Oneway
    fun onManualImeToggle(show: Boolean)
}
