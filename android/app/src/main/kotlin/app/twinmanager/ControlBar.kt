package app.twinmanager

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.text.TextUtils
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView

/**
 * Floats above every app while someone has control. It can be made small, but it is always there.
 * It also notices when the person at the phone touches the screen, anywhere.
 */
@SuppressLint("ViewConstructor") // never made from XML
class ControlBar(context: Context, peer: String, private val finger: Finger) : LinearLayout(context) {
    private val windows = context.getSystemService(WindowManager::class.java)
    private val dp = resources.displayMetrics.density
    /** The last touch here came from the other side. */
    private var remote = false

    private val title = label("$peer is in control").apply { setPadding(px(18), 0, px(12), 0) }
    private val back = label("Take back").apply {
        setTextColor(AMBER)
        background = round(Color.WHITE, 18)
        gravity = Gravity.CENTER
        setPadding(px(16), 0, px(16), 0)
        setOnClickListener { Core.run("revoke") }
    }
    private val less = label("\u2013").apply {
        gravity = Gravity.CENTER
        contentDescription = "Make this bar small"
        // Only the person at the phone decides how much of it is seen.
        setOnClickListener { if (!remote) expand(false) }
    }
    /** All that is left of the bar when it is small. The space around it makes it easier to hit. */
    private val dot = View(context).apply {
        background = InsetDrawable(round(AMBER, 10).apply { setStroke(px(2), Color.WHITE) }, px(10))
        contentDescription = "$peer is in control. Tap to see more."
        setOnClickListener { expand(true) }
    }

    init {
        gravity = Gravity.CENTER_VERTICAL
        addView(title, LayoutParams(0, -2, 1f))
        addView(back, LayoutParams(-2, px(36)))
        addView(less, LayoutParams(px(48), px(52)))
        addView(dot, LayoutParams(px(40), px(40)))
        parts(true)
    }

    /** Throws if Android does not allow it. */
    fun show() = windows.addView(this, place(true))
    fun hide() = windows.removeView(this)

    private fun expand(on: Boolean) {
        parts(on)
        windows.updateViewLayout(this, place(on))
    }
    private fun parts(full: Boolean) {
        for (v in listOf(title, back, less)) v.visibility = if (full) View.VISIBLE else View.GONE
        dot.visibility = if (full) View.GONE else View.VISIBLE
        background = if (full) round(AMBER, 26) else null
        elevation = if (full) 6 * dp else 0f
    }

    private fun place(full: Boolean) = WindowManager.LayoutParams(
        -2, -2, WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH, PixelFormat.TRANSLUCENT,
    ).apply {
        gravity = Gravity.BOTTOM or if (full) Gravity.CENTER_HORIZONTAL else Gravity.END
        x = if (full) 0 else px(2)
        y = if (full) px(12) else px(2)
        this.title = "Twin Manager control"
    }

    /** Android reports the start of touches elsewhere too, those of the other side included. */
    override fun dispatchTouchEvent(e: MotionEvent): Boolean {
        if (e.actionMasked == MotionEvent.ACTION_DOWN || e.actionMasked == MotionEvent.ACTION_OUTSIDE) {
            remote = finger.sent(e.eventTime)
            if (!remote) finger.local()
        }
        return super.dispatchTouchEvent(e)
    }

    private fun px(n: Int) = (n * dp).toInt()
    private fun round(color: Int, radius: Int) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = radius * dp
    }
    private fun label(s: String) = TextView(context).apply {
        text = s
        textSize = 15f
        setTextColor(Color.WHITE)
        gravity = Gravity.CENTER_VERTICAL
        isSingleLine = true
        ellipsize = TextUtils.TruncateAt.END
    }

    private companion object {
        val AMBER = Color.rgb(180, 83, 9)
    }
}
