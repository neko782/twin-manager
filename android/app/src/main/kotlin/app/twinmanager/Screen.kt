package app.twinmanager

import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.projection.MediaProjection
import android.os.Handler
import android.os.Looper
import android.view.Surface

/**
 * Android's permission to see the screen, and the mirror of the screen that belongs to it. Android 14
 * and newer allow one mirror per permission, so it is kept and only given somewhere to draw during a session.
 * [lost] is called on the main thread when Android ends it, or someone does from the status bar.
 */
class Screen(val projection: MediaProjection, private val lost: () -> Unit) {
    private var display: VirtualDisplay? = null
    private var target: Surface? = null
    private var released = false
    private val callback = object : MediaProjection.Callback() {
        override fun onStop() {
            if (release()) lost()
        }
    }

    init { projection.registerCallback(callback, Handler(Looper.getMainLooper())) }

    /** Makes the mirror without a target: it is switched off and nothing is drawn. Android gives up a permission unused for 5 minutes. */
    @Synchronized fun prepare() { if (display == null) create(null, 720, 1280, 320) }

    @Synchronized fun show(s: Surface, w: Int, h: Int, dpi: Int) {
        check(!released) { "Android ended it" }
        target = s
        val d = display ?: return create(s, w, h, dpi)
        d.resize(w, h, dpi)
        d.surface = s
    }
    @Synchronized fun resize(w: Int, h: Int, dpi: Int) { if (!released) display?.resize(w, h, dpi) }

    /** Nothing happens if another session draws somewhere else by now. */
    @Synchronized fun hide(s: Surface) {
        if (target !== s) return
        target = null
        if (!released) display?.surface = null
    }

    private fun create(s: Surface?, w: Int, h: Int, dpi: Int) {
        display = projection.createVirtualDisplay("Twin Manager", w, h, dpi, DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, s, null, null)
            ?: error("no display")
    }

    /** False: that already happened. */
    @Synchronized fun release(): Boolean {
        if (released) return false
        released = true
        projection.unregisterCallback(callback)
        display?.release()
        projection.stop()
        return true
    }
}
