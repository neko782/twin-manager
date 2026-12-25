package app.twinmanager.server

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.Rect
import android.os.Build
import android.text.Editable
import android.text.InputType
import android.text.Selection
import android.text.SpannableStringBuilder
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** The other screen: shows the picture and takes fingers, mouse and keyboard. */
@SuppressLint("ViewConstructor")
class Remote(context: Context) : ViewGroup(context), SurfaceHolder.Callback {
    private val picture = SurfaceView(context)
    private val port = Viewport()
    private var player: Player? = null
    private var session: Session? = null
    private var cutout = Rect()
    /** Covered by keys at the bottom. */
    var covered = 0
        set(v) {
            if (field != v) {
                field = v
                requestLayout()
            }
        }
    var trackpad = false
        set(v) {
            field = v
            restyle()
        }
    var sticky by mutableStateOf(Sticky())
    private val controls get() = session?.run { control && !paused } == true

    private val dp = resources.displayMetrics.density
    private val onTimer = Runnable { gestures.onTimer() }
    private val gestures: Gestures = Gestures(
        port, dp, ViewConfiguration.get(context).scaledTouchSlop.toFloat(), ::send,
        { ms -> removeCallbacks(onTimer); if (ms != null) postDelayed(onTimer, ms) },
        ::place, { performHapticFeedback(HapticFeedbackConstants.LONG_PRESS) },
    )
    private val keys = Keys({ sticky }, { sticky = it }, ::send)
    private var ime: Ime? = null

    init {
        setBackgroundColor(Color.BLACK)
        isFocusable = true
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
        contentDescription = "Shared screen"
        addView(picture)
        picture.holder.addCallback(this)
        picture.pivotX = 0f
        picture.pivotY = 0f
        setOnApplyWindowInsetsListener { _, i ->
            val c = i.getInsets(WindowInsets.Type.displayCutout())
            cutout = Rect(c.left, c.top, c.right, c.bottom)
            requestLayout()
            i
        }
    }

    private fun send(i: Input) {
        session?.let { if (controls || i is Input.Button && !i.down) Core.send(it.id, i) }
    }

    fun show(s: Session?, live: Live?) {
        val before = session
        val could = controls
        if (before?.id != s?.id) {
            port.reset()
            sticky = Sticky()
        }
        // Buttons are let go while that is still allowed.
        if (s == null || !s.control || s.paused) {
            gestures.cancel()
            releaseMouse()
        }
        session = s
        restyle()
        if (player !== live?.player) {
            player?.surface(null)
            player = live?.player
            picture.holder.surface?.takeIf { it.isValid }?.let { player?.surface(it) }
        }
        visibility = if (s == null) GONE else VISIBLE
        if (!controls) {
            // Not every time: the keyboard may be in use for commands.
            if (could) keyboard(false)
        } else if (!could) {
            requestFocus()
            // If it had the focus already, Android still believes that nothing can be typed here.
            context.getSystemService(InputMethodManager::class.java).restartInput(this)
        }
        exclude()
    }
    private fun restyle() {
        gestures.style = when {
            !controls -> Style.VIEW
            trackpad -> Style.TRACKPAD
            session!!.android -> Style.FINGER
            else -> Style.MOUSE
        }
    }
    fun size(w: Int, h: Int) {
        port.video(w, h)
        requestLayout()
    }
    fun letGo() {
        gestures.cancel()
        releaseMouse()
    }

    override fun surfaceCreated(h: SurfaceHolder) { player?.surface(h.surface) }
    override fun surfaceChanged(h: SurfaceHolder, format: Int, w: Int, height: Int) {}
    override fun surfaceDestroyed(h: SurfaceHolder) { player?.surface(null) }

    override fun onMeasure(w: Int, h: Int) = setMeasuredDimension(MeasureSpec.getSize(w), MeasureSpec.getSize(h))
    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        val below = maxOf(cutout.bottom, covered)
        port.area(cutout.left.toFloat(), cutout.top.toFloat(), (r - l - cutout.left - cutout.right).toFloat(), (b - t - cutout.top - below).toFloat())
        val (w, h) = port.baseW.toInt().coerceAtLeast(1) to port.baseH.toInt().coerceAtLeast(1)
        picture.measure(MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY), MeasureSpec.makeMeasureSpec(h, MeasureSpec.EXACTLY))
        picture.layout(0, 0, w, h)
        place()
        exclude()
    }
    /** Zooming only moves and scales what is there, so it is smooth. */
    private fun place() {
        picture.scaleX = port.zoom
        picture.scaleY = port.zoom
        picture.translationX = port.x
        picture.translationY = port.y
    }
    /** Swipes from the edge belong to the other screen while it is controlled. */
    private fun exclude() {
        systemGestureExclusionRects = if (controls) listOf(Rect(0, 0, width, height)) else emptyList()
    }

    // Fingers

    private fun MotionEvent.points(without: Int = -1) = (0 until pointerCount).filter { it != without }.map { Point(getX(it), getY(it)) }
    @SuppressLint("ClickableViewAccessibility") // there is nothing here to click for a screen reader
    override fun onTouchEvent(e: MotionEvent): Boolean {
        if (controls && e.isFromSource(InputDevice.SOURCE_MOUSE)) return mouse(e)
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                if (e.actionMasked == MotionEvent.ACTION_DOWN) ime?.restart()
                gestures.down(e.points(), e.eventTime)
            }
            MotionEvent.ACTION_MOVE -> gestures.move(e.points(), e.eventTime)
            MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_UP -> gestures.up(e.points(e.actionIndex), e.actionIndex == 0, e.eventTime)
            MotionEvent.ACTION_CANCEL -> gestures.cancel()
        }
        return true
    }

    // A real mouse or touchpad

    private var held = 0
    override fun onInterceptTouchEvent(e: MotionEvent) = true
    override fun dispatchGenericMotionEvent(e: MotionEvent) = if (controls && e.isFromSource(InputDevice.SOURCE_MOUSE)) mouse(e) else super.dispatchGenericMotionEvent(e)
    private fun mouse(e: MotionEvent): Boolean {
        val at = port.toPicture(Point(e.x, e.y))
        if (e.actionMasked == MotionEvent.ACTION_SCROLL) {
            gestures.wheel(e.getAxisValue(MotionEvent.AXIS_HSCROLL) * Gestures.NOTCH, e.getAxisValue(MotionEvent.AXIS_VSCROLL) * Gestures.NOTCH)
            return true
        }
        if (Build.VERSION.SDK_INT >= 34 && e.classification == MotionEvent.CLASSIFICATION_TWO_FINGER_SWIPE) {
            // Every sample only has its own part of the way.
            fun way(axis: Int) = (0 until e.historySize).sumOf { e.getHistoricalAxisValue(axis, it).toDouble() }.toFloat() + e.getAxisValue(axis)
            val k = Gestures.NOTCH / (40 * dp)
            if (e.actionMasked == MotionEvent.ACTION_MOVE) gestures.wheel(way(MotionEvent.AXIS_GESTURE_SCROLL_X_DISTANCE) * k, -way(MotionEvent.AXIS_GESTURE_SCROLL_Y_DISTANCE) * k)
            return true
        }
        val end = e.actionMasked == MotionEvent.ACTION_UP || e.actionMasked == MotionEvent.ACTION_CANCEL
        gestures.point(at)
        buttons(if (end) 0 else e.buttonState)
        return true
    }
    private fun buttons(now: Int) {
        if (now and held.inv() != 0) ime?.restart()
        BUTTONS.forEachIndexed { n, b -> if ((now xor held) and b != 0) gestures.button(n, now and b != 0) }
        held = now
    }
    private fun releaseMouse() = buttons(0)

    // Keyboards

    override fun onCheckIsTextEditor() = controls
    override fun onCreateInputConnection(out: EditorInfo): InputConnection? {
        if (!controls) return null
        // Words must arrive as they were typed.
        out.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        out.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        out.initialSelStart = 0
        out.initialSelEnd = 0
        return Ime().also { ime = it }
    }

    fun keyboard(on: Boolean) {
        val m = context.getSystemService(InputMethodManager::class.java)
        if (on) {
            requestFocus()
            m.showSoftInput(this, 0)
        } else m.hideSoftInputFromWindow(windowToken, 0)
    }
    /** One of the keys on screen. */
    fun key(name: String, mods: Mods = Mods()) {
        ime?.restart()
        keys.key(name, mods)
    }

    private var accent = 0
    override fun onKeyDown(code: Int, e: KeyEvent): Boolean {
        // Some mice send Back for their right button, which has been handled already.
        if (code == KeyEvent.KEYCODE_BACK && e.isFromSource(InputDevice.SOURCE_MOUSE) && controls) return true
        if (!controls || e.isSystem) return super.onKeyDown(code, e)
        if (KeyEvent.isModifierKey(code)) return true
        val altGr = e.metaState and KeyEvent.META_ALT_RIGHT_ON != 0
        val mods = Mods(e.isCtrlPressed, e.isAltPressed && !altGr, e.isShiftPressed, e.isMetaPressed)
        val name = Keys.codeKey(code)
        val c = e.unicodeChar
        if (mods.ctrl || mods.alt || mods.win || c == 0 || name == "Enter" || name == "Tab") {
            if (name == null) return super.onKeyDown(code, e)
            key(name, mods)
            return true
        }
        if (c and KeyCharacterMap.COMBINING_ACCENT != 0) {
            accent = c and KeyCharacterMap.COMBINING_ACCENT_MASK
            return true
        }
        val full = if (accent != 0) KeyCharacterMap.getDeadChar(accent, c).takeIf { it != 0 } ?: c else c
        accent = 0
        ime?.restart()
        keys.text(String(Character.toChars(full)))
        return true
    }
    override fun onKeyUp(code: Int, e: KeyEvent) =
        if (controls && !e.isSystem && (KeyEvent.isModifierKey(code) || Keys.codeKey(code) != null || e.unicodeChar != 0)) true else super.onKeyUp(code, e)

    /**
     * What the on-screen keyboard believes to edit. It may still change what it wrote, so after every step
     * the remote text is brought in line. Whenever the cursor may be elsewhere, it starts over empty.
     */
    private inner class Ime : BaseInputConnection(this@Remote, true) {
        private val text = SpannableStringBuilder()
        private var sent = ""
        private var batch = 0
        private val input = context.getSystemService(InputMethodManager::class.java)

        init { Selection.setSelection(text, 0) }
        override fun getEditable(): Editable = text

        fun restart() {
            if (sent.isEmpty() && text.isEmpty()) return
            text.clear()
            sent = ""
            input.restartInput(this@Remote)
        }

        private fun sync() {
            if (batch > 0 || ime !== this) return
            val now = text.toString()
            if (now != sent) {
                val plain = keys.edit(sent, now)
                sent = now
                if (!plain || now.length > 2000 && getComposingSpanStart(text) < 0) return restart()
            }
            input.updateSelection(this@Remote, Selection.getSelectionStart(text), Selection.getSelectionEnd(text), getComposingSpanStart(text), getComposingSpanEnd(text))
        }
        override fun beginBatchEdit(): Boolean {
            batch++
            return true
        }
        override fun endBatchEdit(): Boolean {
            if (batch > 0) batch--
            sync()
            return batch > 0
        }
        private fun edit(f: () -> Boolean): Boolean {
            beginBatchEdit()
            return f().also { endBatchEdit() }
        }

        override fun commitText(t: CharSequence?, at: Int) = edit { super.commitText(t, at) }
        override fun setComposingText(t: CharSequence?, at: Int) = edit { super.setComposingText(t, at) }
        override fun finishComposingText() = edit { super.finishComposingText() }
        override fun deleteSurroundingText(before: Int, after: Int) = delete(before, after) { super.deleteSurroundingText(before, after) }
        override fun deleteSurroundingTextInCodePoints(before: Int, after: Int) = delete(before, after) { super.deleteSurroundingTextInCodePoints(before, after) }
        private fun delete(before: Int, after: Int, f: () -> Boolean): Boolean {
            if (text.isNotEmpty()) return edit(f)
            // There is text over there that is not known here.
            repeat(before.coerceIn(0, 50)) { keys.key("Backspace") }
            repeat(after.coerceIn(0, 50)) { keys.key("Delete") }
            return true
        }
        override fun setSelection(from: Int, to: Int): Boolean {
            val now = Selection.getSelectionEnd(text)
            if (from != to || to == now || to !in 0..text.length) return true
            // Swiping along the space bar moves the cursor.
            val steps = Character.codePointCount(text, minOf(to, now), maxOf(to, now))
            repeat(steps) { keys.key(if (to < now) "Left" else "Right") }
            restart()
            return true
        }
        override fun sendKeyEvent(e: KeyEvent): Boolean {
            if (e.keyCode == KeyEvent.KEYCODE_DEL && e.action == KeyEvent.ACTION_DOWN && !e.isCtrlPressed && text.isNotEmpty() && !sticky.mods.any) {
                return edit {
                    text.delete(Character.offsetByCodePoints(text, text.length, -1), text.length)
                    true
                }
            }
            return if (e.action == KeyEvent.ACTION_DOWN) onKeyDown(e.keyCode, e) else true
        }
        override fun performEditorAction(action: Int): Boolean {
            key("Enter")
            return true
        }
    }

    private companion object {
        val BUTTONS = listOf(MotionEvent.BUTTON_PRIMARY, MotionEvent.BUTTON_SECONDARY, MotionEvent.BUTTON_TERTIARY)
    }
}
