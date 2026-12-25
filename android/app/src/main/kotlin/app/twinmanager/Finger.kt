package app.twinmanager

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.accessibilityservice.GestureDescription.StrokeDescription
import android.graphics.Path
import android.graphics.PointF
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.ViewConfiguration
import kotlin.math.abs
import kotlin.math.sign

/**
 * A finger that follows the remote pointer live. Android only takes finished pieces of a gesture, so
 * short pieces are chained: each continues where the last one ended, without lifting in between.
 * Everything here runs on the main thread.
 */
class Finger(private val service: AccessibilityService) {
    private sealed interface Step
    private data class Down(val p: PointF) : Step
    private data class Move(val p: PointF, val ms: Long) : Step
    /** Null: lift wherever the finger is. */
    private data class Up(val p: PointF?) : Step
    private data class LongPress(val p: PointF) : Step

    private val steps = ArrayDeque<Step>()
    /** The last piece, while the finger touches the screen. */
    private var stroke: StrokeDescription? = null
    private var at = PointF()
    private var busy = false
    /** The remote mouse button is down. */
    private var pressed = false
    /** The core holds remote input back after a real touch. This covers what it had handed out just before. */
    private var quietUntil = 0L
    private val quiet get() = SystemClock.uptimeMillis() < quietUntil

    /** From sending to Android's answer, for the last few pieces that put the finger down. */
    private val downs = ArrayDeque<LongArray>()

    private val handler = Handler(Looper.getMainLooper())
    private val slop = ViewConfiguration.get(service).scaledTouchSlop
    private var scroll: PointF? = null
    private var sideways = false
    private val endScroll = Runnable(::stopScroll)

    fun down(p: PointF) {
        if (quiet) return
        stopScroll()
        pressed = true
        steps += Down(p)
        next()
    }
    fun move(p: PointF) {
        if (!pressed) return
        steps += Move(p, 8)
        next()
    }
    fun up(p: PointF) {
        if (!pressed) return
        pressed = false
        steps += Up(p)
        next()
    }
    fun longPress(p: PointF) {
        if (quiet) return
        stopScroll()
        steps += LongPress(p)
        next()
    }

    /** Scrolls by dragging a finger from [p]; it lifts once the wheel stops. Distances are in pixels. */
    fun scroll(p: PointF, dx: Float, dy: Float, w: Float, h: Float) {
        if (pressed || quiet) return // already dragging something
        var from = scroll
        if (from == null) {
            sideways = abs(dx) > abs(dy)
            from = PointF(p.x, p.y)
            steps += Down(p)
        }
        var d = if (sideways) dx else dy
        if (d == 0f) return
        // Apps ignore the first few pixels of a drag.
        if (scroll == null) d += sign(d) * slop
        val to = if (sideways) PointF((from.x + d).coerceIn(w * .03f, w * .97f), from.y) else PointF(from.x, (from.y + d).coerceIn(h * .08f, h * .92f))
        steps += Move(to, 50)
        scroll = to
        handler.removeCallbacks(endScroll)
        // At the edge the finger has to be put down again to go on.
        if (abs(to.x - from.x) + abs(to.y - from.y) < abs(d) - 1) stopScroll() else handler.postDelayed(endScroll, 150)
        next()
    }
    private fun stopScroll() {
        handler.removeCallbacks(endScroll)
        if (scroll == null) return
        scroll = null
        steps += Up(null)
        next()
    }

    /** Control ended or is not allowed right now: nothing that is still waiting may happen. */
    fun release() {
        handler.removeCallbacks(endScroll)
        scroll = null
        pressed = false
        steps.clear()
        if (stroke != null) steps += Up(null)
        next()
    }

    /** Whether a touch that began at [t] came from here. Real touches meanwhile cancel ours, so they are noticed anyway. */
    fun sent(t: Long) = downs.any { t in it[0]..it[1] }

    /** Somebody touched the real screen. That always wins, even against a viewer who keeps pressing. */
    fun local() {
        quietUntil = SystemClock.uptimeMillis() + 200
        Core.run("local_input")
        release()
    }

    private fun next() {
        while (!busy) {
            val s = steps.removeFirstOrNull() ?: return
            when (s) {
                // Never touch this app, also if it came to the front just now.
                is Down -> if (!Ours.visible) send(StrokeDescription(line(s.p, listOf(s.p)), 0, 10, true), s.p, false, true)
                is LongPress -> if (!Ours.visible) send(StrokeDescription(line(s.p, listOf(s.p)), 0, 700), s.p, true, true)
                is Move, is Up -> {
                    val held = stroke ?: continue // the touch was cancelled, wait for a new one
                    // Everything that came in meanwhile becomes one piece, a little faster than real time to catch up.
                    val points = mutableListOf<PointF>()
                    var ms = 0L
                    var step: Step = s
                    while (true) {
                        if (step is Move) {
                            points += step.p
                            ms += step.ms
                        } else if (step is Up) {
                            points += step.p ?: points.lastOrNull() ?: at
                            break
                        }
                        val following = steps.firstOrNull()
                        if (following !is Move && following !is Up) break
                        step = steps.removeFirst()
                    }
                    val lift = step is Up
                    send(held.continueStroke(line(at, points), 0, ms.coerceIn(16, 100), !lift), points.last(), lift)
                }
            }
        }
    }

    private fun line(from: PointF, to: List<PointF>) = Path().apply {
        moveTo(from.x, from.y)
        to.forEach { lineTo(it.x, it.y) }
    }

    private fun send(s: StrokeDescription, end: PointF, lift: Boolean, down: Boolean = false) {
        stroke = if (lift) null else s
        at = end
        busy = true
        val time = longArrayOf(SystemClock.uptimeMillis(), Long.MAX_VALUE)
        if (down) {
            downs += time
            if (downs.size > 8) downs.removeFirst()
        }
        val sent = service.dispatchGesture(GestureDescription.Builder().addStroke(s).build(), object : AccessibilityService.GestureResultCallback() {
            override fun onCompleted(g: GestureDescription?) {
                time[1] = SystemClock.uptimeMillis()
                busy = false
                next()
            }
            override fun onCancelled(g: GestureDescription?) {
                time[1] = SystemClock.uptimeMillis()
                busy = false
                stroke = null
                local()
            }
        }, null)
        if (!sent) {
            // Android did not take it; nobody touched anything.
            downs -= time
            busy = false
            stroke = null
            release()
        }
    }
}
