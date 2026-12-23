package app.twinmanager

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Color
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.PointF
import android.os.SystemClock
import android.view.Gravity
import android.view.KeyEvent
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject

/**
 * Performs taps and typing. The user has to switch it on in Android's settings, and it only acts
 * on events the core hands out, i.e. while control is granted. It cannot read window contents.
 */
class ControlService : AccessibilityService() {
    private var path: MutableList<PointF>? = null
    private var pressed = 0L
    private var bar: LinearLayout? = null
    private val onStatus: (Status) -> Unit = ::showBar

    override fun onServiceConnected() {
        current = this
        Core.listen(onStatus)
    }
    override fun onUnbind(i: android.content.Intent?): Boolean {
        disconnect()
        return super.onUnbind(i)
    }
    override fun onDestroy() {
        disconnect()
        super.onDestroy()
    }
    private fun disconnect() {
        if (current !== this) return
        current = null
        Core.unlisten(onStatus)
        Core.run("revoke")
        hideBar()
    }
    override fun onAccessibilityEvent(e: AccessibilityEvent?) {}
    override fun onInterrupt() {}

    fun perform(e: JSONObject) {
        val kind = e.getString("k")
        if (kind == "release_all") {
            path = null
            return
        }
        // Never operate this app: a viewer could otherwise approve its own requests.
        if (Ours.visible) {
            path = null
            // Leaving the app is fine, otherwise control would be stuck there.
            if (kind != "key" || e.getString("key") !in setOf("Back", "HomeScreen", "Recents")) return
        }
        when (kind) {
            "move" -> path?.add(point(e))
            "button" -> button(e)
            "wheel" -> {
                val p = point(e)
                val h = resources.displayMetrics.heightPixels
                val d = (e.getInt("dy") / 120f * h * 0.12f).coerceIn(-h * 0.35f, h * 0.35f)
                gesture(listOf(p, PointF(p.x, (p.y + d).coerceIn(1f, screen().second - 1f))), 120)
            }
            "text" -> inputMethod?.currentInputConnection?.commitText(e.getString("s"), 1, null)
            "key" -> key(e)
        }
    }

    private fun screen() = getSystemService(WindowManager::class.java).maximumWindowMetrics.bounds.run { width().toFloat() to height().toFloat() }
    private fun point(e: JSONObject): PointF {
        val (w, h) = screen()
        return PointF(e.getInt("x") / 65535f * (w - 1), e.getInt("y") / 65535f * (h - 1))
    }

    private fun button(e: JSONObject) {
        val p = point(e)
        val down = e.getBoolean("down")
        when (e.getInt("button")) {
            0 -> if (down) {
                path = mutableListOf(p)
                pressed = SystemClock.uptimeMillis()
            } else {
                val points = path ?: return
                path = null
                points += p
                gesture(points, SystemClock.uptimeMillis() - pressed)
            }
            1 -> if (down) gesture(listOf(p, p), 700) // right click = long press
        }
    }

    private fun gesture(points: List<PointF>, ms: Long) {
        val line = Path().apply {
            moveTo(points[0].x, points[0].y)
            points.drop(1).forEach { lineTo(it.x, it.y) }
        }
        val stroke = GestureDescription.StrokeDescription(line, 0, ms.coerceIn(40, 10_000))
        dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, null)
    }

    private fun key(e: JSONObject) {
        val name = e.getString("key")
        when (name) {
            "Back", "Escape" -> { performGlobalAction(GLOBAL_ACTION_BACK); return }
            "HomeScreen" -> { performGlobalAction(GLOBAL_ACTION_HOME); return }
            "Recents" -> { performGlobalAction(GLOBAL_ACTION_RECENTS); return }
        }
        val code = when (name) {
            "Enter" -> KeyEvent.KEYCODE_ENTER
            "Backspace" -> KeyEvent.KEYCODE_DEL
            "Delete" -> KeyEvent.KEYCODE_FORWARD_DEL
            "Tab" -> KeyEvent.KEYCODE_TAB
            "Up" -> KeyEvent.KEYCODE_DPAD_UP
            "Down" -> KeyEvent.KEYCODE_DPAD_DOWN
            "Left" -> KeyEvent.KEYCODE_DPAD_LEFT
            "Right" -> KeyEvent.KEYCODE_DPAD_RIGHT
            "Home" -> KeyEvent.KEYCODE_MOVE_HOME
            "End" -> KeyEvent.KEYCODE_MOVE_END
            "PageUp" -> KeyEvent.KEYCODE_PAGE_UP
            "PageDown" -> KeyEvent.KEYCODE_PAGE_DOWN
            else -> if (name.length == 1 && name[0] in 'A'..'Z') KeyEvent.KEYCODE_A + (name[0] - 'A') else return
        }
        var meta = 0
        if (e.getBoolean("ctrl")) meta = meta or KeyEvent.META_CTRL_ON or KeyEvent.META_CTRL_LEFT_ON
        if (e.getBoolean("shift")) meta = meta or KeyEvent.META_SHIFT_ON or KeyEvent.META_SHIFT_LEFT_ON
        if (e.getBoolean("alt")) meta = meta or KeyEvent.META_ALT_ON or KeyEvent.META_ALT_LEFT_ON
        val input = inputMethod?.currentInputConnection ?: return
        val t = SystemClock.uptimeMillis()
        input.sendKeyEvent(KeyEvent(t, t, KeyEvent.ACTION_DOWN, code, 0, meta))
        input.sendKeyEvent(KeyEvent(t, t, KeyEvent.ACTION_UP, code, 0, meta))
    }

    /** While someone has control, a bar with an off switch floats above every app. */
    private fun showBar(s: Status) {
        val l = s.live
        if (l == null || !l.control) return hideBar()
        if (bar != null) return
        val dp = resources.displayMetrics.density
        val view = LinearLayout(this).apply {
            setBackgroundColor(Color.rgb(180, 83, 9))
            gravity = Gravity.CENTER_VERTICAL
            setPadding((14 * dp).toInt(), 0, (6 * dp).toInt(), 0)
            addView(TextView(context).apply {
                text = "${l.peer} is in control"
                setTextColor(Color.WHITE)
                maxLines = 1
            }, LinearLayout.LayoutParams(0, -2, 1f))
            addView(Button(context).apply {
                text = "Take back"
                isAllCaps = false
                setOnClickListener { Core.run("revoke") }
            })
        }
        val p = WindowManager.LayoutParams(
            -1, -2, WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL, PixelFormat.TRANSLUCENT,
        ).apply { gravity = Gravity.BOTTOM }
        try {
            getSystemService(WindowManager::class.java).addView(view, p)
            bar = view
        } catch (_: Exception) {
            Core.run("revoke") // no visible off switch, no control
        }
    }
    private fun hideBar() {
        bar?.let { getSystemService(WindowManager::class.java).removeView(it) }
        bar = null
    }

    companion object {
        var current by mutableStateOf<ControlService?>(null) // the main screen follows it
            private set
    }
}
