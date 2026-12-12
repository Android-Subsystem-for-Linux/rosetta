package com.github.rosetta.app.display

import androidx.compose.ui.Modifier
import androidx.compose.ui.node.ModifierNodeElement
import androidx.compose.ui.platform.InspectorInfo
import androidx.compose.ui.platform.PlatformTextInputModifierNode
import androidx.compose.ui.platform.establishTextInputSession
import com.github.rosetta.sys.display.DisplayInputConnection
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/**
 * Pure Compose text-input modifier hosting [DisplayInputConnection] via
 * [PlatformTextInputModifierNode], removing the need for a custom Android IME `View`.
 */
internal object DisplayImeInput {
    fun Modifier.bind(active: Boolean, sink: DisplayInputConnection.Sink): Modifier =
        this then Element(active = active, sink = sink)

    private data class Element(val active: Boolean, val sink: DisplayInputConnection.Sink) :
        ModifierNodeElement<Node>() {
        override fun create(): Node = Node(active = active, sink = sink)

        override fun update(node: Node) = node.update(active = active, sink = sink)

        override fun InspectorInfo.inspectableProperties() {
            name = "displayImeInput"
            properties["active"] = active
        }
    }

    private class Node(var active: Boolean, var sink: DisplayInputConnection.Sink) :
        Modifier.Node(),
        PlatformTextInputModifierNode {
        private var sessionJob: Job? = null

        override fun onAttach() = sync()

        override fun onDetach() {
            sessionJob?.cancel()
            sessionJob = null
        }

        fun update(active: Boolean, sink: DisplayInputConnection.Sink) {
            val changed = this.active != active
            this.active = active
            this.sink = sink
            if (changed && isAttached) sync()
        }

        private fun sync() {
            sessionJob?.cancel()
            sessionJob = null
            if (!active) return
            sessionJob = coroutineScope.launch {
                establishTextInputSession {
                    if (view.findFocus() !== view) {
                        view.clearFocus()
                        view.requestFocus()
                    }
                    startInputMethod { outAttrs ->
                        DisplayInputConnection.configureEditorInfo(outAttrs)
                        DisplayInputConnection(view, sink)
                    }
                }
            }
        }
    }
}
