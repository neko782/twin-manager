package app.twinmanager

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import android.accessibilityservice.AccessibilityService
import android.graphics.PointF
import android.os.SystemClock
import android.view.KeyEvent
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import org.json.JSONObject

/**
 * Performs taps and typing. The user has to switch it on in Android's settings, and it only acts
 * on events the core hands out, i.e. while control is granted. It cannot read window contents.
 */
class ControlService : AccessibilityService() {
    private val finger by lazy { Finger(this) }
    private var bar: ControlBar? = null
    private var barFor = 0L
    private val onStatus: (Status) -> Unit = ::showBar

    override fun onServiceConnected() {
        current = this
        Core.run("can_control", true)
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
        Core.run("can_control", false)
        Core.unlisten(onStatus)
        Core.run("revoke")
        hideBar()
    }
    override fun onAccessibilityEvent(e: AccessibilityEvent?) {}
    override fun onInterrupt() {}

    fun perform(e: JSONObject) {
        val kind = e.getString("k")
        if (kind == "release_all") {
            finger.release()
            return
        }
        // Never operate this app: a viewer could otherwise approve its own requests.
        if (Ours.visible) {
            finger.release()
            // Leaving the app is fine, otherwise control would be stuck there.
            if (kind != "key" || e.getString("key") !in setOf("Back", "HomeScreen", "Recents")) return
        }
        // The bar follows the status, which can be a moment behind. Nothing happens before it is there.
        if (bar == null) showBar(Core.now())
        if (bar == null) return
        when (kind) {
            "move" -> finger.move(point(e))
            "button" -> button(e)
            "wheel" -> {
                val (w, h) = screen()
                val step = h * 0.12f / 120
                finger.scroll(point(e), -e.getInt("dx") * step, e.getInt("dy") * step, w, h)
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
            0 -> if (down) finger.down(p) else finger.up(p)
            1 -> if (down) finger.longPress(p) // right click
        }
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
        if (bar != null && barFor == l.id) return
        hideBar()
        barFor = l.id
        try {
            bar = ControlBar(this, l.peer, finger).also { it.show() }
        } catch (_: Exception) {
            Core.run("revoke", "control") // no visible off switch, no control
        }
    }
    private fun hideBar() {
        bar?.hide()
        bar = null
    }

    companion object {
        var current by mutableStateOf<ControlService?>(null) // the main screen follows it
            private set
    }
}
