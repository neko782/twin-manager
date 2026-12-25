package app.twinmanager.server

import kotlin.math.abs
import kotlin.math.hypot

data class Point(val x: Float, val y: Float) {
    fun to(o: Point) = hypot(x - o.x, y - o.y)
}

/** Where the picture is on this screen, in pixels, and which part of it is looked at. */
class Viewport {
    private var left = 0f
    private var top = 0f
    private var areaW = 1f
    private var areaH = 1f
    private var videoW = 16f
    private var videoH = 9f
    var zoom = 1f
        private set
    private var panX = 0f
    private var panY = 0f

    /** Size at zoom 1. */
    val baseW get() = videoW * fit
    val baseH get() = videoH * fit
    private val fit get() = minOf(areaW / videoW, areaH / videoH)
    val width get() = baseW * zoom
    val height get() = baseH * zoom
    val x get() = left + (areaW - width) / 2 + panX
    val y get() = top + (areaH - height) / 2 + panY

    fun area(l: Float, t: Float, w: Float, h: Float) {
        left = l
        top = t
        areaW = w.coerceAtLeast(1f)
        areaH = h.coerceAtLeast(1f)
        clamp()
    }
    fun video(w: Int, h: Int) {
        // Another shape is another screen, or the same one turned.
        if (abs(videoW / videoH - w.toFloat() / h) > 0.05f) reset()
        videoW = w.toFloat()
        videoH = h.toFloat()
        clamp()
    }
    fun reset() {
        zoom = 1f
        panX = 0f
        panY = 0f
    }

    /** Position in the picture, 0 to 1. */
    fun toPicture(p: Point) = Point(((p.x - x) / width).coerceIn(0f, 1f), ((p.y - y) / height).coerceIn(0f, 1f))
    fun near(p: Point, margin: Float) = p.x in x - margin..x + width + margin && p.y in y - margin..y + height + margin

    /** What is under [c] stays there while the picture grows by [factor]. */
    fun pinch(c: Point, factor: Float) {
        val before = toFraction(c)
        zoom = (zoom * factor).coerceIn(1f, 8f)
        panX += c.x - (x + before.x * width)
        panY += c.y - (y + before.y * height)
        clamp()
    }
    fun pan(dx: Float, dy: Float) {
        panX += dx
        panY += dy
        clamp()
    }
    /** Moves the view so that this place in the picture can be seen. */
    fun show(p: Point) {
        val (mx, my) = areaW * 0.15f to areaH * 0.15f
        val (px, py) = x + p.x * width to y + p.y * height
        pan(px.coerceIn(left + mx, left + areaW - mx) - px, py.coerceIn(top + my, top + areaH - my) - py)
    }

    private fun toFraction(p: Point) = Point((p.x - x) / width, (p.y - y) / height)
    private fun clamp() {
        val (mx, my) = maxOf(0f, (width - areaW) / 2) to maxOf(0f, (height - areaH) / 2)
        panX = panX.coerceIn(-mx, mx)
        panY = panY.coerceIn(-my, my)
    }
}
