package com.github.asl.rosetta.display.controls

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathBuilder
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** Lightweight 24dp vector glyphs for `DisplayController` remote-control surfaces. */
internal object DisplayIcons {
    val ControlHub: ImageVector by lazy {
        strokeIcon("ControlHub") {
            // Clean 4-dot control grid + outer touch ring hint
            circle(8.5f, 8.5f, 2f)
            circle(15.5f, 8.5f, 2f)
            circle(8.5f, 15.5f, 2f)
            circle(15.5f, 15.5f, 2f)
        }
    }

    val Trackpad: ImageVector by lazy {
        strokeIcon("Trackpad") {
            roundRect(3f, 4f, 18f, 16f, 2.5f)
            moveTo(3f, 15f)
            horizontalLineTo(21f)
            moveTo(12f, 15f)
            verticalLineTo(20f)
        }
    }

    val TouchPointer: ImageVector by lazy {
        strokeIcon("TouchPointer") {
            // Tap rings + pointer cursor
            moveTo(7.5f, 11f)
            curveTo(7.5f, 8.5f, 9.5f, 6.5f, 12f, 6.5f)
            curveTo(14.5f, 6.5f, 16.5f, 8.5f, 16.5f, 11f)
            moveTo(12f, 10.5f)
            verticalLineTo(20f)
            moveTo(12f, 10.5f)
            lineTo(9.5f, 13f)
            moveTo(12f, 10.5f)
            lineTo(14.5f, 13f)
            moveTo(5f, 11f)
            curveTo(5f, 7.1f, 8.1f, 4f, 12f, 4f)
            curveTo(15.9f, 4f, 19f, 7.1f, 19f, 11f)
        }
    }

    val Multitouch: ImageVector by lazy {
        strokeIcon("Multitouch") {
            circle(8f, 9f, 2.2f)
            circle(16f, 9f, 2.2f)
            moveTo(8f, 11.2f)
            verticalLineTo(19f)
            moveTo(16f, 11.2f)
            verticalLineTo(19f)
            moveTo(12f, 14f)
            verticalLineTo(19f)
            circle(12f, 11.8f, 1.8f)
        }
    }

    val Keyboard: ImageVector by lazy {
        strokeIcon("Keyboard") {
            roundRect(2.5f, 5.5f, 19f, 13f, 2.5f)
            moveTo(6.5f, 9.5f)
            horizontalLineTo(8f)
            moveTo(11f, 9.5f)
            horizontalLineTo(13f)
            moveTo(16f, 9.5f)
            horizontalLineTo(17.5f)
            moveTo(6.5f, 12.5f)
            horizontalLineTo(8.5f)
            moveTo(11.5f, 12.5f)
            horizontalLineTo(13.5f)
            moveTo(16.5f, 12.5f)
            horizontalLineTo(17.5f)
            moveTo(8f, 15.5f)
            horizontalLineTo(16f)
        }
    }

    val KeyboardHide: ImageVector by lazy {
        strokeIcon("KeyboardHide") {
            roundRect(3f, 3.5f, 18f, 11f, 2f)
            moveTo(7f, 7.5f)
            horizontalLineTo(9f)
            moveTo(11.5f, 7.5f)
            horizontalLineTo(13.5f)
            moveTo(16f, 7.5f)
            horizontalLineTo(17f)
            moveTo(8.5f, 11f)
            horizontalLineTo(15.5f)
            moveTo(8.5f, 18f)
            lineTo(12f, 21f)
            lineTo(15.5f, 18f)
        }
    }

    val Mouse: ImageVector by lazy {
        strokeIcon("Mouse") {
            roundRect(6.5f, 3f, 11f, 18f, 5.5f)
            moveTo(12f, 7f)
            verticalLineTo(10.5f)
            moveTo(6.5f, 11.5f)
            horizontalLineTo(17.5f)
        }
    }

    val Shortcuts: ImageVector by lazy {
        strokeIcon("Shortcuts") {
            // Command key glyph (⌘)
            roundRect(4f, 4f, 5f, 5f, 2.5f)
            roundRect(15f, 4f, 5f, 5f, 2.5f)
            roundRect(4f, 15f, 5f, 5f, 2.5f)
            roundRect(15f, 15f, 5f, 5f, 2.5f)
            moveTo(9f, 9f)
            horizontalLineTo(15f)
            verticalLineTo(15f)
            horizontalLineTo(9f)
            close()
        }
    }

    val Rotate: ImageVector by lazy {
        strokeIcon("Rotate") {
            roundRect(7f, 4f, 10f, 16f, 2f)
            moveTo(4f, 10f)
            curveTo(4f, 7f, 5.5f, 5f, 7f, 4.5f)
            moveTo(20f, 14f)
            curveTo(20f, 17f, 18.5f, 19f, 17f, 19.5f)
            moveTo(3f, 8.5f)
            lineTo(4f, 10.5f)
            lineTo(6f, 9.2f)
            moveTo(21f, 15.5f)
            lineTo(20f, 13.5f)
            lineTo(18f, 14.8f)
        }
    }

    val ZoomIn: ImageVector by lazy {
        strokeIcon("ZoomIn") {
            circle(10.5f, 10.5f, 6.5f)
            moveTo(15.5f, 15.5f)
            lineTo(20.5f, 20.5f)
            moveTo(10.5f, 7.5f)
            verticalLineTo(13.5f)
            moveTo(7.5f, 10.5f)
            horizontalLineTo(13.5f)
        }
    }

    val ZoomReset: ImageVector by lazy {
        strokeIcon("ZoomReset") {
            moveTo(4f, 9f)
            verticalLineTo(5f)
            horizontalLineTo(8f)
            moveTo(20f, 9f)
            verticalLineTo(5f)
            horizontalLineTo(16f)
            moveTo(4f, 15f)
            verticalLineTo(19f)
            horizontalLineTo(8f)
            moveTo(20f, 15f)
            verticalLineTo(19f)
            horizontalLineTo(16f)
            circle(12f, 12f, 2f)
        }
    }

    val DragLock: ImageVector by lazy {
        strokeIcon("DragLock") {
            roundRect(5.5f, 10.5f, 13f, 9.5f, 2.5f)
            moveTo(8.5f, 10.5f)
            verticalLineTo(7.5f)
            curveTo(8.5f, 5.5f, 10f, 4f, 12f, 4f)
            curveTo(14f, 4f, 15.5f, 5.5f, 15.5f, 7.5f)
            verticalLineTo(10.5f)
            moveTo(12f, 14f)
            verticalLineTo(16.5f)
        }
    }

    val Clipboard: ImageVector by lazy {
        strokeIcon("Clipboard") {
            roundRect(5f, 5f, 14f, 16f, 2.5f)
            roundRect(8.5f, 3f, 7f, 4f, 1.5f)
            moveTo(9f, 11.5f)
            horizontalLineTo(15f)
            moveTo(9f, 15.5f)
            horizontalLineTo(13.5f)
        }
    }

    val Settings: ImageVector by lazy {
        strokeIcon("Settings") {
            moveTo(4f, 7f)
            horizontalLineTo(20f)
            moveTo(4f, 12f)
            horizontalLineTo(20f)
            moveTo(4f, 17f)
            horizontalLineTo(20f)
            circle(9f, 7f, 2f)
            circle(15f, 12f, 2f)
            circle(10f, 17f, 2f)
        }
    }

    val Exit: ImageVector by lazy {
        strokeIcon("Exit") {
            moveTo(14f, 4.5f)
            horizontalLineTo(6.5f)
            curveTo(5.4f, 4.5f, 4.5f, 5.4f, 4.5f, 6.5f)
            verticalLineTo(17.5f)
            curveTo(4.5f, 18.6f, 5.4f, 19.5f, 6.5f, 19.5f)
            horizontalLineTo(14f)
            moveTo(10.5f, 12f)
            horizontalLineTo(20f)
            moveTo(16.5f, 8.5f)
            lineTo(20f, 12f)
            lineTo(16.5f, 15.5f)
        }
    }

    val Close: ImageVector by lazy {
        strokeIcon("Close") {
            moveTo(6.5f, 6.5f)
            lineTo(17.5f, 17.5f)
            moveTo(17.5f, 6.5f)
            lineTo(6.5f, 17.5f)
        }
    }

    val DragHandle: ImageVector by lazy {
        strokeIcon("DragHandle") {
            circle(9.5f, 7f, 0.9f)
            circle(14.5f, 7f, 0.9f)
            circle(9.5f, 12f, 0.9f)
            circle(14.5f, 12f, 0.9f)
            circle(9.5f, 17f, 0.9f)
            circle(14.5f, 17f, 0.9f)
        }
    }

    val ArrowBack: ImageVector by lazy {
        strokeIcon("ArrowBack") {
            moveTo(19f, 12f)
            horizontalLineTo(5.5f)
            moveTo(11.5f, 6f)
            lineTo(5.5f, 12f)
            lineTo(11.5f, 18f)
        }
    }

    val Refresh: ImageVector by lazy {
        strokeIcon("Refresh") {
            moveTo(19.5f, 12f)
            curveTo(19.5f, 16.1f, 16.1f, 19.5f, 12f, 19.5f)
            curveTo(7.9f, 19.5f, 4.5f, 16.1f, 4.5f, 12f)
            curveTo(4.5f, 7.9f, 7.9f, 4.5f, 12f, 4.5f)
            curveTo(14.8f, 4.5f, 17.2f, 6f, 18.5f, 8.3f)
            moveTo(19.5f, 4.5f)
            verticalLineTo(8.5f)
            horizontalLineTo(15.5f)
        }
    }

    fun strokeIcon(
        name: String,
        size: Dp = 24.dp,
        strokeWidth: Float = 1.9f,
        block: PathBuilder.() -> Unit,
    ): ImageVector = ImageVector.Builder(
        name = name,
        defaultWidth = size,
        defaultHeight = size,
        viewportWidth = 24f,
        viewportHeight = 24f,
    ).apply {
        path(
            fill = null,
            stroke = SolidColor(Color.Black),
            strokeLineWidth = strokeWidth,
            strokeLineCap = StrokeCap.Round,
            strokeLineJoin = StrokeJoin.Round,
            pathBuilder = block,
        )
    }.build()

    private fun PathBuilder.circle(cx: Float, cy: Float, r: Float) {
        moveTo(cx + r, cy)
        arcTo(r, r, 0f, isMoreThanHalf = true, isPositiveArc = true, cx - r, cy)
        arcTo(r, r, 0f, isMoreThanHalf = true, isPositiveArc = true, cx + r, cy)
        close()
    }

    private fun PathBuilder.roundRect(x: Float, y: Float, w: Float, h: Float, r: Float) {
        val rr = r.coerceAtMost(minOf(w, h) / 2f)
        moveTo(x + rr, y)
        horizontalLineTo(x + w - rr)
        quadTo(x + w, y, x + w, y + rr)
        verticalLineTo(y + h - rr)
        quadTo(x + w, y + h, x + w - rr, y + h)
        horizontalLineTo(x + rr)
        quadTo(x, y + h, x, y + h - rr)
        verticalLineTo(y + rr)
        quadTo(x, y, x + rr, y)
        close()
    }
}
