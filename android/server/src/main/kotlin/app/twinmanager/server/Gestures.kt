package app.twinmanager.server

/** What fingers on the picture mean. */
enum class Style {
    /** Only look: zoom and move the view. */
    VIEW,
    /** The other device is a phone: this finger is a finger there. */
    FINGER,
    /** Tap where to click. */
    MOUSE,
    /** Push the pointer around. */
    TRACKPAD,
}

/**
 * Turns fingers into remote input. Two fingers scroll (not for phones, where one finger does) or zoom,
 * three always move the view. [timer] calls [onTimer] after that many ms; null stops it.
 */
class Gestures(
    private val port: Viewport,
    private val dp: Float,
    private val slop: Float,
    private val send: (Input) -> Unit,
    private val timer: (Long?) -> Unit,
    private val viewChanged: () -> Unit,
    private val buzz: () -> Unit,
) {
    private enum class Phase { IDLE, WAIT, HELD, DRAG, POINT, PAN, SEVERAL, WHEEL, ZOOM, DONE }

    var style = Style.VIEW
        set(v) {
            if (field != v) cancel()
            field = v
        }
    /** The remote pointer, as far as it was moved from here. */
    var pointer = Point(0.5f, 0.5f)
        private set
    private var phase = Phase.IDLE
    private var start = Point(0f, 0f)
    private var last = start
    private var spread = 0f
    private var startSpread = 0f
    private var downAt = 0L
    private var lastAt = 0L
    private var pressed = false
    private var tap = start
    private var tapAt = -1000L
    private var wheelX = 0f
    private var wheelY = 0f

    /** [p]: every finger on the screen, the first one first. */
    fun down(p: List<Point>, t: Long) {
        if (p.size == 1) {
            phase = Phase.WAIT
            start = p[0]
            last = start
            downAt = t
            lastAt = t
            // A second finger may still follow, so a press waits for a moment.
            when (style) {
                Style.FINGER -> timer(80)
                Style.MOUSE, Style.TRACKPAD -> timer(450)
                Style.VIEW -> {}
            }
            return
        }
        if (phase == Phase.DRAG || phase == Phase.DONE) return
        timer(null)
        if (phase != Phase.WHEEL && phase != Phase.ZOOM) phase = Phase.SEVERAL
        if (p.size > 2) phase = Phase.ZOOM
        measure(p)
        start = last
        startSpread = spread
    }

    fun move(p: List<Point>, t: Long) {
        val at = p[0]
        if (phase == Phase.WAIT && at.to(start) > slop) {
            timer(null)
            phase = when (style) {
                Style.VIEW -> Phase.PAN
                Style.TRACKPAD -> Phase.POINT
                else -> if (press(start)) Phase.DRAG else Phase.DONE
            }
        }
        if (phase == Phase.HELD && at.to(start) > slop) {
            button(0, true)
            phase = Phase.DRAG
        }
        when (phase) {
            Phase.PAN -> {
                port.pan(at.x - last.x, at.y - last.y)
                viewChanged()
            }
            Phase.POINT -> push(at, t)
            Phase.DRAG -> if (style == Style.TRACKPAD) push(at, t) else point(port.toPicture(at))
            Phase.SEVERAL, Phase.WHEEL, Phase.ZOOM -> if (p.size > 1) several(p)
            else -> {}
        }
        if (p.size == 1 || phase == Phase.DRAG) last = at
        lastAt = t
    }

    private fun several(p: List<Point>) {
        val (c, s) = last to spread
        measure(p)
        if (phase == Phase.SEVERAL) {
            val grown = kotlin.math.abs(spread - startSpread)
            val moved = last.to(start)
            if (grown > slop && grown > moved) phase = Phase.ZOOM
            else if (moved > slop) {
                phase = if (style == Style.MOUSE || style == Style.TRACKPAD) Phase.WHEEL else Phase.ZOOM
                if (style == Style.MOUSE) pointer = port.toPicture(start)
            }
        }
        if (phase == Phase.WHEEL) wheel((c.x - last.x) * NOTCH / (40 * dp), (last.y - c.y) * NOTCH / (40 * dp))
        if (phase == Phase.ZOOM) {
            port.pan(last.x - c.x, last.y - c.y)
            if (s > 1) port.pinch(last, spread / s)
            viewChanged()
        }
    }
    private fun measure(p: List<Point>) {
        last = Point(p.map { it.x }.average().toFloat(), p.map { it.y }.average().toFloat())
        spread = 2 * p.map { it.to(last) }.average().toFloat()
    }

    /** [p]: the fingers that are still there; [first]: the first one was lifted. */
    fun up(p: List<Point>, first: Boolean, t: Long) {
        if (p.isNotEmpty()) {
            when (phase) {
                Phase.DRAG -> if (first) release()
                Phase.WHEEL, Phase.ZOOM -> if (p.size > 1) measure(p) else phase = Phase.DONE
                else -> {}
            }
            return
        }
        timer(null)
        when (phase) {
            Phase.WAIT -> when (style) {
                Style.VIEW -> {}
                Style.FINGER -> if (press(start)) button(0, false)
                Style.TRACKPAD -> click(0)
                Style.MOUSE -> {
                    // The second tap of a double click has to hit the same spot.
                    val at = if (t - tapAt < 400 && start.to(tap) < 3 * slop) tap else start
                    tap = at
                    tapAt = t
                    if (press(at)) button(0, false)
                }
            }
            Phase.HELD -> click(1)
            Phase.SEVERAL -> if (t - downAt < 300) when (style) {
                Style.MOUSE -> {
                    pointer = port.toPicture(start)
                    click(1)
                }
                Style.TRACKPAD -> click(1)
                else -> {}
            }
            Phase.DRAG -> release()
            else -> {}
        }
        phase = Phase.IDLE
    }

    fun onTimer() {
        if (phase != Phase.WAIT) return
        when (style) {
            Style.FINGER -> phase = if (press(start)) Phase.DRAG else Phase.DONE
            Style.MOUSE -> {
                phase = Phase.DONE
                if (port.near(start, 3 * slop)) {
                    pointer = port.toPicture(start)
                    click(1)
                    buzz()
                }
            }
            Style.TRACKPAD -> {
                phase = Phase.HELD // now either a drag or, if lifted, a right click
                buzz()
            }
            Style.VIEW -> {}
        }
    }

    /** Lets go of everything. */
    fun cancel() {
        timer(null)
        if (pressed) release()
        phase = Phase.IDLE
    }
    private fun release() {
        button(0, false)
        phase = Phase.DONE
    }

    /** False: that was beside the picture. */
    private fun press(p: Point): Boolean {
        if (!port.near(p, 3 * slop)) return false
        pointer = port.toPicture(p)
        button(0, true)
        return true
    }
    private fun click(b: Int) {
        button(b, true)
        button(b, false)
    }
    fun button(b: Int, down: Boolean) {
        if (b == 0) pressed = down
        send(Input.Button(wire(pointer.x), wire(pointer.y), b, down))
    }

    fun point(p: Point) {
        if (wire(p.x) == wire(pointer.x) && wire(p.y) == wire(pointer.y)) return
        pointer = p
        send(Input.Move(wire(p.x), wire(p.y)))
    }
    private fun push(at: Point, t: Long) {
        // Slow is precise, fast goes far.
        val speed = at.to(last) / dp / (t - lastAt).coerceAtLeast(1)
        val k = (0.5f + speed * 1.2f).coerceAtMost(2.5f)
        point(Point((pointer.x + (at.x - last.x) * k / port.width).coerceIn(0f, 1f), (pointer.y + (at.y - last.y) * k / port.height).coerceIn(0f, 1f)))
        if (port.zoom > 1) {
            port.show(pointer)
            viewChanged()
        }
    }

    /** 120 is one notch of a mouse wheel; up and right are positive. Small steps are collected. */
    fun wheel(dx: Float, dy: Float) {
        wheelX += dx
        wheelY += dy
        val x = if (kotlin.math.abs(wheelX) >= STEP) wheelX.toInt() else 0
        val y = if (kotlin.math.abs(wheelY) >= STEP) wheelY.toInt() else 0
        if (x == 0 && y == 0) return
        wheelX -= x
        wheelY -= y
        send(Input.Wheel(wire(pointer.x), wire(pointer.y), x.coerceIn(-32000, 32000), y.coerceIn(-32000, 32000)))
    }

    companion object {
        const val NOTCH = 120f
        private const val STEP = 20
        fun wire(f: Float) = (f * 65535).toInt().coerceIn(0, 65535)
    }
}
