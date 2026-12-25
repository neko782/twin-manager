package app.twinmanager.server

import android.media.MediaCodec
import android.media.MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Surface
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.nio.ByteBuffer
import kotlin.concurrent.thread

object Codecs {
    const val H264 = 0
    const val HEVC = 1
    const val AV1 = 2
    private val mime = arrayOf(MediaFormat.MIMETYPE_VIDEO_AVC, MediaFormat.MIMETYPE_VIDEO_HEVC, MediaFormat.MIMETYPE_VIDEO_AV1)
    fun type(codec: Int) = mime[codec]
    private val list by lazy { MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { !it.isEncoder } }

    /** Decoders for this, the best one first. */
    private fun all(codec: Int) = list.filter { c -> c.supportedTypes.any { it.equals(mime[codec], true) } }.sortedByDescending { it.getCapabilitiesForType(mime[codec]).isFeatureSupported(FEATURE_LowLatency) }
    fun hardware(codec: Int) = all(codec).firstOrNull { it.isHardwareAccelerated }
    fun software(codec: Int) = all(codec).firstOrNull { !it.isHardwareAccelerated }
    fun hardwareMask() = mime.indices.sumOf { if (hardware(it) != null) 1 shl it else 0 }
}

/**
 * The parameter sets at the start of a key frame, as Android wants them when a decoder is set up:
 * SPS and PPS apart for H.264, all in one for HEVC. AV1 needs nothing.
 */
fun parameterSets(codec: Int, d: ByteArray): List<ByteArray> {
    if (codec == Codecs.AV1) return emptyList()
    val found = List(if (codec == Codecs.H264) 2 else 1) { java.io.ByteArrayOutputStream() }
    fun next(from: Int): Int {
        for (i in from..d.size - 3) if (d[i] == 0.toByte() && d[i + 1] == 0.toByte() && d[i + 2] == 1.toByte()) return i
        return -1
    }
    var at = next(0)
    while (at >= 0 && at + 3 < d.size) {
        val start = at + 3
        val type = d[start].toInt().let { if (codec == Codecs.H264) it and 31 else it shr 1 and 63 }
        val slot = when {
            codec == Codecs.H264 && type in 7..8 -> type - 7
            codec == Codecs.HEVC && type in 32..34 -> 0
            // The picture itself: nothing but data follows.
            if (codec == Codecs.H264) type in 1..5 else type < 32 -> break
            else -> -1
        }
        at = next(start)
        if (slot < 0) continue
        var end = if (at < 0) d.size else at
        while (end > start && d[end - 1] == 0.toByte()) end--
        found[slot].write(byteArrayOf(0, 0, 0, 1))
        found[slot].write(d, start, end - start)
    }
    return found.map { it.toByteArray() }.filter { it.isNotEmpty() }
}

/**
 * Decodes straight onto the screen. The host only sends more once pictures are answered, and they are
 * answered when the decoder has taken them, so nothing piles up here.
 */
class Player(private val session: Long) {
    /** Something can be seen. */
    var showing by mutableStateOf(false)
        private set
    /** Width and height, once known. */
    var size by mutableStateOf<Pair<Int, Int>?>(null)
        private set
    private val main = Handler(Looper.getMainLooper())

    private val lock = Object()
    private var wanted: Surface? = null
    private var used: Surface? = null
    private var over = false

    /** Returns once the previous surface is no longer in use, as Android demands. */
    fun surface(s: Surface?) = synchronized(lock) {
        wanted = s
        lock.notifyAll()
        val end = System.nanoTime() + 3_000_000_000
        while (!over && used !== wanted && System.nanoTime() < end) lock.wait(100)
    }

    /** Until the next picture. */
    fun hide() { showing = false }

    fun start() {
        thread(name = "video") {
            try {
                run()
            } catch (e: Exception) {
                Log.w(TAG, "video", e)
                Core.run("disconnect", "The picture could not be shown: ${e.message}")
            } finally {
                decoder?.release()
                synchronized(lock) {
                    over = true
                    used = null
                    lock.notifyAll()
                }
            }
        }
    }

    @Volatile private var decoder: Decoder? = null
    private val given = mutableSetOf<Int>()
    private var software = false
    private var errors = 0
    private var asked = 0L

    private fun drop() {
        decoder?.release()
        decoder = null
    }
    private fun keyframe() {
        val now = System.nanoTime()
        if (now - asked < 500_000_000) return
        asked = now
        Core.send(session, "keyframe")
    }

    private fun run() {
        while (true) {
            if (synchronized(lock) { wanted !== used }) {
                drop()
                val s = synchronized(lock) {
                    used = wanted
                    lock.notifyAll()
                    used
                }
                main.post { showing = false }
                // A new decoder has to start with a complete picture.
                asked = 0
                if (s != null) keyframe()
            }
            val surface = used
            if (surface == null) {
                // In the background: nothing is decoded, but the connection is kept going.
                val p = Core.video(session, 20) ?: return
                if (p.data.isNotEmpty()) Core.send(session, "ack")
                continue
            }
            val d = decoder
            try {
                if (d != null && d.drain(if (d.busy) 3000 else 0)) {
                    errors = 0
                    val now = d.w to d.h
                    main.post {
                        if (decoder === d && Core.state.session?.paused != true) {
                            size = now
                            showing = true
                        }
                    }
                }
            } catch (e: Exception) {
                failed(d!!.codec, surface, e, e is Decoder.Silent)
                continue
            }
            if (d != null && d.busy && d.inside >= 3) continue
            val p = Core.video(session, if (d?.busy == true) 0 else 10) ?: return
            if (p.data.isEmpty()) continue
            // Also if it fails: the host counts answers.
            try {
                show(p, surface)
            } finally {
                Core.send(session, "ack")
            }
        }
    }

    private fun show(p: Picture, surface: Surface) {
        if (p.codec in given) return // was still on its way
        val d = decoder
        if (d == null || d.codec != p.codec || d.w != p.w || d.h != p.h) {
            if (!p.key) return keyframe()
            drop()
            try {
                val info = (if (software) null else Codecs.hardware(p.codec)) ?: Codecs.software(p.codec) ?: Codecs.hardware(p.codec) ?: error("no decoder")
                decoder = Decoder(info.name, p, surface)
                Log.i(TAG, "decoding ${Codecs.type(p.codec)} ${p.w}x${p.h} with ${info.name}")
            } catch (e: Exception) {
                return failed(p.codec, surface, e, true)
            }
        }
        try {
            decoder!!.feed(p.data)
        } catch (e: Exception) {
            failed(p.codec, surface, e, false)
        }
    }

    /** [hopeless]: trying the same again makes no sense. */
    private fun failed(codec: Int, surface: Surface, e: Exception, hopeless: Boolean) {
        drop()
        // Leaving the app takes the surface away, which says nothing about the codec.
        if (!surface.isValid || synchronized(lock) { wanted !== used }) return
        Log.w(TAG, "decoder for ${Codecs.type(codec)}", e)
        errors++
        if (codec != Codecs.H264 && (hopeless || errors >= 3)) {
            errors = 0
            given += codec
            Core.send(session, "codec_failed") { put("codec", if (codec == Codecs.HEVC) "hevc" else "av1") }
            return
        }
        if (codec == Codecs.H264 && (hopeless || errors >= 3)) {
            if (software) throw e
            errors = 0
            software = true
        }
        keyframe()
    }

    private companion object { const val TAG = "TwinManagerServer" }
}

private class Decoder(name: String, first: Picture, surface: Surface) {
    class Silent : Exception("no picture came out")

    val codec = first.codec
    val w = first.w
    val h = first.h
    private val c = MediaCodec.createByCodecName(name)
    private val info = MediaCodec.BufferInfo()
    /** Pictures put in and not yet out. */
    var inside = 0
        private set
    private var lastIn = 0L
    private var firstIn = 0L
    private var worked = false
    /** Not for long: some decoders keep a picture until the next one comes. */
    val busy get() = inside > 0 && System.nanoTime() - lastIn < 100_000_000

    init {
        try {
            val f = MediaFormat.createVideoFormat(Codecs.type(codec), w, h).apply {
                parameterSets(codec, first.data).forEachIndexed { i, b -> setByteBuffer("csd-$i", ByteBuffer.wrap(b)) }
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, 60)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(w * h * 3 / 2, 1 shl 20))
                if (c.codecInfo.getCapabilitiesForType(Codecs.type(codec)).isFeatureSupported(FEATURE_LowLatency)) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            c.configure(f, surface, null, 0)
            c.start()
        } catch (e: Exception) {
            c.release()
            throw e
        }
    }

    fun feed(data: ByteArray) {
        val end = System.nanoTime() + 500_000_000
        var i = c.dequeueInputBuffer(0)
        while (i < 0) {
            check(System.nanoTime() < end) { "the decoder is stuck" }
            drain(0)
            i = c.dequeueInputBuffer(5000)
        }
        c.getInputBuffer(i)!!.apply { clear(); put(data) }
        val now = System.nanoTime()
        c.queueInputBuffer(i, 0, data.size, now / 1000, 0)
        if (firstIn == 0L) firstIn = now
        lastIn = now
        inside++
    }

    /** Shows the newest finished picture; older ones are skipped. True: there was one. */
    fun drain(waitUs: Long): Boolean {
        var newest = -1
        var wait = waitUs
        while (true) {
            val i = c.dequeueOutputBuffer(info, wait)
            wait = 0
            if (i == MediaCodec.INFO_TRY_AGAIN_LATER) break
            if (i < 0) continue
            if (newest >= 0) c.releaseOutputBuffer(newest, false)
            newest = i
            inside = maxOf(0, inside - 1)
        }
        if (newest >= 0) {
            c.releaseOutputBuffer(newest, true)
            worked = true
        } else if (!worked && firstIn != 0L && System.nanoTime() - firstIn > 3_000_000_000) throw Silent()
        return newest >= 0
    }

    fun release() = c.release()
}
