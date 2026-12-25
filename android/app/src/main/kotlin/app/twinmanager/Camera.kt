package app.twinmanager

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.YuvImage
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.hardware.display.DisplayManager
import android.media.Image
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Size
import android.view.Display
import android.view.Surface
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.ByteArrayOutputStream

/** Sends pictures from the camera while that is wanted, and has it open only then. */
class Camera(private val context: Context, private val session: Long) {
    private val manager = context.getSystemService(CameraManager::class.java)
    private val thread = HandlerThread("camera").apply { start() }
    private val handler = Handler(thread.looper)
    private var open: Open? = null
    private var running = true

    private val tick = object : Runnable {
        override fun run() {
            if (!running) return
            val o = open
            val want = Core.wantsCamera(session)
            if (o != null && (!want || o.back != back)) close()
            if (want && open == null) try {
                open = Open(back)
            } catch (e: Exception) {
                failed("The camera does not work: ${e.message}")
            }
            handler.postDelayed(this, 150)
        }
    }

    fun start() { handler.post(tick) }
    fun stop() {
        handler.post {
            running = false
            close()
            thread.quitSafely()
        }
    }
    private fun close() {
        open?.close()
        open = null
    }
    private fun failed(why: String) {
        close()
        Log.w("TwinManager", why)
        Core.failed(session, Extra.CAMERA, why)
    }

    /** Everything runs on [thread]. */
    @SuppressLint("MissingPermission") // asked for before, and failing is handled
    private inner class Open(val back: Boolean) : CameraDevice.StateCallback() {
        private val id = find(manager, back) ?: error("there is none")
        private val about = manager.getCameraCharacteristics(id)
        private val front = about[CameraCharacteristics.LENS_FACING] == CameraCharacteristics.LENS_FACING_FRONT
        private val size = about[CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP]!!.getOutputSizes(ImageFormat.YUV_420_888).let(::fitting)
        private val reader = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
        private var device: CameraDevice? = null
        private var closed = false

        init {
            reader.setOnImageAvailableListener({ r -> r.acquireLatestImage()?.use { if (!closed && Core.cameraReady(session)) send(it) } }, handler)
            try {
                manager.openCamera(id, this, handler)
            } catch (e: Exception) {
                reader.close()
                throw e
            }
        }

        override fun onOpened(d: CameraDevice) {
            if (closed) return d.close()
            device = d
            try {
                val request = d.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply { addTarget(reader.surface) }.build()
                d.createCaptureSession(SessionConfiguration(SessionConfiguration.SESSION_REGULAR, listOf(OutputConfiguration(reader.surface)), handler::post, object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(s: CameraCaptureSession) {
                        if (!closed) try {
                            s.setRepeatingRequest(request, null, handler)
                        } catch (e: Exception) { end("${e.message}") }
                    }
                    override fun onConfigureFailed(s: CameraCaptureSession) = end("it could not be set up")
                }))
            } catch (e: Exception) { end("${e.message}") }
        }
        override fun onDisconnected(d: CameraDevice) {
            d.close()
            end("another app uses it")
        }
        override fun onError(d: CameraDevice, error: Int) {
            d.close()
            end("error $error")
        }
        private fun end(why: String) { if (!closed) failed("The camera does not work: $why") }

        private fun send(i: Image) {
            val display = context.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
            val turned = when (display?.rotation) { Surface.ROTATION_90 -> 90; Surface.ROTATION_180 -> 180; Surface.ROTATION_270 -> 270; else -> 0 }
            val sensor = about[CameraCharacteristics.SENSOR_ORIENTATION] ?: 0
            val turn = (if (front) sensor + turned else sensor - turned + 360) % 360
            val p = i.planes.map { Plane(ByteArray(it.buffer.remaining()).also(it.buffer::get), it.rowStride, it.pixelStride) }
            val w = if (turn % 180 == 0) i.width else i.height
            val h = if (turn % 180 == 0) i.height else i.width
            val out = ByteArrayOutputStream(200_000)
            YuvImage(upright(p[0], p[1], p[2], i.width, i.height, turn), ImageFormat.NV21, w, h, null).compressToJpeg(Rect(0, 0, w, h), 65, out)
            Core.camera(session, out.toByteArray())
        }

        fun close() {
            closed = true
            device?.close()
            reader.close()
        }
    }

    companion object {
        /** Which one, chosen at the phone. */
        var back by mutableStateOf(false)

        fun allowed(c: Context) = c.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
        fun exists(c: Context) = try {
            c.getSystemService(CameraManager::class.java).cameraIdList.isNotEmpty()
        } catch (_: Exception) { false }

        private fun find(m: CameraManager, back: Boolean): String? {
            val want = if (back) CameraCharacteristics.LENS_FACING_BACK else CameraCharacteristics.LENS_FACING_FRONT
            val all = m.cameraIdList
            return all.firstOrNull { m.getCameraCharacteristics(it)[CameraCharacteristics.LENS_FACING] == want } ?: all.firstOrNull()
        }
        /** The largest that is not needlessly large. */
        private fun fitting(all: Array<Size>) =
            all.filter { it.width <= 1280 && it.height <= 960 }.maxByOrNull { it.width * it.height } ?: all.minBy { it.width * it.height }
    }
}

/** One part of a picture as cameras deliver it: with gaps between rows and sometimes between values. */
class Plane(val data: ByteArray, val row: Int, val pixel: Int)

/** The same picture turned clockwise by [turn] degrees, as NV21. */
fun upright(y: Plane, u: Plane, v: Plane, w: Int, h: Int, turn: Int): ByteArray {
    val out = ByteArray(w * h * 3 / 2)
    var at = 0
    fun each(w: Int, h: Int, put: (Int, Int) -> Unit) {
        val (ow, oh) = if (turn % 180 == 0) w to h else h to w
        for (r in 0 until oh) for (c in 0 until ow) when (turn) {
            90 -> put(r, h - 1 - c)
            180 -> put(w - 1 - c, h - 1 - r)
            270 -> put(w - 1 - r, c)
            else -> put(c, r)
        }
    }
    each(w, h) { c, r -> out[at++] = y.data[r * y.row + c * y.pixel] }
    each(w / 2, h / 2) { c, r ->
        out[at++] = v.data[r * v.row + c * v.pixel]
        out[at++] = u.data[r * u.row + c * u.pixel]
    }
    return out
}
