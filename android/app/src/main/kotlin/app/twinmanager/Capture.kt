package app.twinmanager

import android.content.Context
import android.graphics.SurfaceTexture
import android.hardware.display.DisplayManager
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLExt
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Log
import android.view.Surface
import android.view.WindowManager
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.concurrent.thread
import kotlin.math.abs

object Codecs {
    const val H264 = 0
    const val AV1 = 2
    private val mime = arrayOf(MediaFormat.MIMETYPE_VIDEO_AVC, MediaFormat.MIMETYPE_VIDEO_HEVC, MediaFormat.MIMETYPE_VIDEO_AV1)
    fun type(codec: Int) = mime[codec]
    private val list by lazy { MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { it.isEncoder } }

    fun hardware(codec: Int) = list.firstOrNull { c -> c.isHardwareAccelerated && c.supportedTypes.any { it.equals(mime[codec], true) } }
    fun hardwareMask() = mime.indices.sumOf { if (hardware(it) != null) 1 shl it else 0 }
}

/**
 * Screen -> GPU texture -> encoder. The texture only ever holds the newest picture, and it is only
 * encoded when the link is ready for it. So a slow link means fewer pictures, never older ones.
 */
class Capture(private val context: Context, private val projection: MediaProjection, val session: Long) {
    @Volatile private var running = true
    private val lock = Object()
    private var fresh = false

    fun start() {
        // Also called when the user stops sharing from Android's own status bar chip.
        projection.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                if (running) Core.run("fail", "Sharing was stopped")
                running = false
            }
        }, Handler(Looper.getMainLooper()))
        thread(name = "capture") {
            try {
                run()
            } catch (e: Exception) {
                Log.w("TwinManager", "capture", e)
                if (running) Core.run("fail", "Screen capture failed: ${e.message}")
            } finally {
                running = false
                projection.stop()
            }
        }
    }

    fun stop() { running = false }

    private fun screen(): Pair<Int, Int> {
        val b = context.getSystemService(WindowManager::class.java).maximumWindowMetrics.bounds
        val k = minOf(1f, 1600f / maxOf(b.width(), b.height()))
        return (b.width() * k).toInt() / 16 * 16 to (b.height() * k).toInt() / 16 * 16
    }

    private class Encoder(val codec: Int, val w: Int, val h: Int, var bps: Int) {
        private val c: MediaCodec
        val surface: Surface
        private val info = MediaCodec.BufferInfo()
        private var header = ByteArray(0)
        /** Pictures put in and not yet out. */
        var inside = 0
        var lastIn = 0L

        init {
            val type = Codecs.type(codec)
            val hw = Codecs.hardware(codec)
            c = if (hw != null) MediaCodec.createByCodecName(hw.name) else MediaCodec.createEncoderByType(type)
            try {
                val f = MediaFormat.createVideoFormat(type, w, h).apply {
                    setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                    setInteger(MediaFormat.KEY_BIT_RATE, bps)
                    setInteger(MediaFormat.KEY_FRAME_RATE, 30)
                    setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 3600) // only when asked for
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, 60)
                    setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                    setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                    setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
                    val caps = c.codecInfo.getCapabilitiesForType(type).encoderCapabilities
                    if (caps?.isBitrateModeSupported(MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR) == true) {
                        setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR)
                    }
                }
                c.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                surface = c.createInputSurface()
                c.start()
            } catch (e: Exception) {
                c.release()
                throw e
            }
        }

        fun bitrate(b: Int) {
            if (abs(b - bps) < bps / 20) return
            bps = b
            c.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, b) })
        }
        fun keyframe() = c.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })

        /** Sends whatever is finished. False: the session is over. */
        fun drain(session: Long, waitUs: Long): Boolean {
            var wait = waitUs
            while (true) {
                val i = c.dequeueOutputBuffer(info, wait)
                wait = 0
                if (i == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) continue
                if (i < 0) return true
                val bytes = ByteArray(info.size)
                c.getOutputBuffer(i)!!.apply { position(info.offset); limit(info.offset + info.size) }.get(bytes)
                c.releaseOutputBuffer(i, false)
                if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                    // AV1 repeats this inside its key frames, in another format.
                    if (codec != Codecs.AV1) header = bytes
                    continue
                }
                if (bytes.isEmpty()) continue
                inside = maxOf(0, inside - 1)
                val key = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                if (!Core.frame(session, codec, key, w, h, if (key) header + bytes else bytes)) return false
            }
        }
        fun release() {
            c.release()
            surface.release()
        }
    }

    private fun run() {
        val gl = Gl()
        val events = HandlerThread("frames").apply { start() }
        val texture = SurfaceTexture(gl.texture)
        texture.setOnFrameAvailableListener({ synchronized(lock) { fresh = true; lock.notify() } }, Handler(events.looper))
        val input = Surface(texture)
        var size = screen()
        texture.setDefaultBufferSize(size.first, size.second)
        val dpi = context.resources.configuration.densityDpi
        val display = projection.createVirtualDisplay(
            "Twin Manager", size.first, size.second, dpi, DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, input, null, null,
        ) ?: error("no display")
        var encoder: Encoder? = null
        var drawn = 0L
        var again = 0
        var force = false
        var seen = false
        try {
            while (running) {
                val e = encoder
                val busy = e != null && e.inside > 0
                val plan = Core.plan(session, if (busy) 0 else 20) ?: return
                if (e != null && !e.drain(session, if (busy) 4000 else 0)) return
                if (plan.paused) {
                    Thread.sleep(50)
                    continue
                }
                if (screen() != size) {
                    size = screen()
                    texture.setDefaultBufferSize(size.first, size.second)
                    display.resize(size.first, size.second, dpi)
                }
                val now = System.nanoTime()
                val w = maxOf(size.first * plan.percent / 100 / 16 * 16, 160)
                val h = maxOf(size.second * plan.percent / 100 / 16 * 16, 160)
                try {
                    if (e != null && e.codec != Codecs.H264 && e.inside > 0 && now - e.lastIn > 2_000_000_000) error("no output")
                    if (e == null || e.codec != plan.codec || e.w != w || e.h != h) {
                        gl.target(null)
                        e?.release()
                        encoder = null
                        encoder = Encoder(plan.codec, w, h, plan.bps).also { gl.target(it.surface) }
                        Log.i("TwinManager", "encoding ${Codecs.type(plan.codec)} ${w}x$h at ${plan.bps / 1000} kbit/s")
                        force = true
                    }
                    val enc = encoder!!
                    enc.bitrate(plan.bps)
                    if (plan.key) {
                        enc.keyframe()
                        force = true
                    }
                    if (!plan.ready || enc.inside >= 2 || now - drawn < 1_000_000_000L / plan.fps - 2_000_000) {
                        if (enc.inside == 0) Thread.sleep(3)
                        continue
                    }
                    val new = synchronized(lock) {
                        if (!fresh && !force) lock.wait(10)
                        fresh.also { fresh = false }
                    }
                    if (new) {
                        texture.updateTexImage()
                        seen = true
                        // Once the picture stands still, a few repeats let the encoder sharpen it.
                        again = 6
                    } else {
                        if (!seen) continue
                        if (!force) {
                            if (again == 0 || now - drawn < 150_000_000) continue
                            again--
                        }
                    }
                    force = false
                    gl.draw(texture, w, h, now)
                    enc.inside++
                    enc.lastIn = now
                    drawn = now
                } catch (x: Exception) {
                    Log.w("TwinManager", "codec ${plan.codec} failed", x)
                    if (!Core.codecFailed(session, plan.codec)) throw x
                    gl.target(null)
                    encoder?.release()
                    encoder = null
                }
            }
        } finally {
            gl.target(null)
            encoder?.release()
            display.release()
            input.release()
            texture.release()
            events.quitSafely()
            gl.release()
        }
    }
}

/** Just enough OpenGL to copy, and scale, the screen texture onto the encoder's surface. */
private class Gl {
    private val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
    private val config: EGLConfig
    private val context: android.opengl.EGLContext
    private val idle: android.opengl.EGLSurface
    private var surface: android.opengl.EGLSurface? = null
    val texture: Int
    private val program: Int
    private val matrix = FloatArray(16)

    init {
        check(EGL14.eglInitialize(display, IntArray(1), 0, IntArray(1), 0)) { "no EGL" }
        val configs = arrayOfNulls<EGLConfig>(1)
        val attributes = intArrayOf(
            EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8, EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT or EGL14.EGL_PBUFFER_BIT, EGLExt.EGL_RECORDABLE_ANDROID, 1, EGL14.EGL_NONE,
        )
        EGL14.eglChooseConfig(display, attributes, 0, configs, 0, 1, IntArray(1), 0)
        config = checkNotNull(configs[0]) { "no EGL config" }
        context = EGL14.eglCreateContext(display, config, EGL14.EGL_NO_CONTEXT, intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE), 0)
        idle = EGL14.eglCreatePbufferSurface(display, config, intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE), 0)
        check(EGL14.eglMakeCurrent(display, idle, idle, context)) { "EGL error ${EGL14.eglGetError()}" }
        val ids = IntArray(1)
        GLES20.glGenTextures(1, ids, 0)
        texture = ids[0]
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture)
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR)
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR)
        program = GLES20.glCreateProgram()
        shader(GLES20.GL_VERTEX_SHADER, "attribute vec2 p; uniform mat4 m; varying vec2 t; void main() { gl_Position = vec4(p, 0., 1.); t = (m * vec4(p * .5 + .5, 0., 1.)).xy; }")
        shader(GLES20.GL_FRAGMENT_SHADER, "#extension GL_OES_EGL_image_external : require\nprecision mediump float; varying highp vec2 t; uniform samplerExternalOES s; void main() { gl_FragColor = texture2D(s, t); }")
        GLES20.glLinkProgram(program)
        GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, ids, 0)
        check(ids[0] == 1) { GLES20.glGetProgramInfoLog(program) }
        GLES20.glUseProgram(program)
        val p = GLES20.glGetAttribLocation(program, "p")
        GLES20.glEnableVertexAttribArray(p)
        // Copied into a buffer of the driver's own. Given a pointer instead, it would keep reading memory
        // that Android may already have reused.
        val corners = ByteBuffer.allocateDirect(32).order(ByteOrder.nativeOrder()).asFloatBuffer()
        corners.put(floatArrayOf(-1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f)).position(0)
        GLES20.glGenBuffers(1, ids, 0)
        GLES20.glBindBuffer(GLES20.GL_ARRAY_BUFFER, ids[0])
        GLES20.glBufferData(GLES20.GL_ARRAY_BUFFER, 32, corners, GLES20.GL_STATIC_DRAW)
        GLES20.glVertexAttribPointer(p, 2, GLES20.GL_FLOAT, false, 0, 0)
    }

    private fun shader(type: Int, source: String) {
        val s = GLES20.glCreateShader(type)
        GLES20.glShaderSource(s, source)
        GLES20.glCompileShader(s)
        GLES20.glAttachShader(program, s)
    }

    /** Must be called with null before the previous surface is released. */
    fun target(s: Surface?) {
        EGL14.eglMakeCurrent(display, idle, idle, context)
        surface?.let { EGL14.eglDestroySurface(display, it) }
        surface = s?.let { EGL14.eglCreateWindowSurface(display, config, it, intArrayOf(EGL14.EGL_NONE), 0) }
        surface?.let { check(EGL14.eglMakeCurrent(display, it, it, context)) { "EGL error ${EGL14.eglGetError()}" } }
    }

    fun draw(t: SurfaceTexture, w: Int, h: Int, time: Long) {
        t.getTransformMatrix(matrix)
        GLES20.glViewport(0, 0, w, h)
        GLES20.glUniformMatrix4fv(GLES20.glGetUniformLocation(program, "m"), 1, false, matrix, 0)
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
        EGLExt.eglPresentationTimeANDROID(display, surface, time)
        check(EGL14.eglSwapBuffers(display, surface)) { "EGL error ${EGL14.eglGetError()}" }
    }

    fun release() {
        EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
        EGL14.eglDestroySurface(display, idle)
        EGL14.eglDestroyContext(display, context)
        EGL14.eglReleaseThread()
    }
}
