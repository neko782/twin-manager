package app.twinmanager.server

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.SharedPreferences
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit
import kotlin.concurrent.thread

/** Whether sound may be heard. */
object Sound {
    private lateinit var prefs: SharedPreferences
    private var muted by mutableStateOf(false)
    /** Off until switched on again: headphones were unplugged or another app took over. */
    var hushed by mutableStateOf(false)
    @Volatile var visible = false
    val on get() = !muted && !hushed

    fun load(c: Context) {
        prefs = c.getSharedPreferences("app", Context.MODE_PRIVATE)
        muted = prefs.getBoolean("muted", false)
    }
    fun toggle() {
        muted = on
        hushed = false
        prefs.edit { putBoolean("muted", muted) }
    }
}

/** Waiting samples. Once there are more than [limit], the oldest are thrown away. */
class Backlog(private val limit: Int) {
    private val pieces = ArrayDeque<ShortArray>()
    private var from = 0
    var size = 0
        private set

    fun add(p: ShortArray) {
        pieces += p
        size += p.size
        while (size > limit && pieces.size > 1) drop()
    }
    /** [use] gets an array, where to start and how much there is, and returns how much it took. */
    fun take(use: (ShortArray, Int, Int) -> Int) {
        val p = pieces.firstOrNull() ?: return
        val n = use(p, from, p.size - from)
        from += n
        size -= n
        if (from >= p.size) drop()
    }
    private fun drop() {
        size -= pieces.removeFirst().size - from
        from = 0
    }
    fun clear() {
        pieces.clear()
        from = 0
        size = 0
    }
}

/** Android's leave to be heard, for everything a session plays. */
class Focus(context: Context) {
    private val audio = context.getSystemService(AudioManager::class.java)
    /** Taken over for a moment, by a call for example. */
    @Volatile private var interrupted = false
    @Volatile private var held = false
    private var refused = 0L
    private val users = mutableSetOf<Any>()
    private val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN).setAudioAttributes(USAGE).setOnAudioFocusChangeListener({
        when (it) {
            AudioManager.AUDIOFOCUS_GAIN -> interrupted = false
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> interrupted = true
            AudioManager.AUDIOFOCUS_LOSS -> {
                held = false
                Sound.hushed = true
            }
        }
    }, Handler(Looper.getMainLooper())).build()

    @Synchronized fun allowed(who: Any): Boolean {
        users += who
        val now = System.nanoTime()
        if (!held && now - refused > 2_000_000_000) {
            held = audio.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
            if (!held) refused = now
        }
        return held && !interrupted
    }
    /** Lets others play again once nobody here needs it. */
    @Synchronized fun leave(who: Any) {
        if (!users.remove(who) || users.isNotEmpty()) return
        if (held) audio.abandonAudioFocusRequest(request)
        held = false
        interrupted = false
    }

    companion object {
        val USAGE: AudioAttributes = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build()
    }
}

/** Plays the session's sound, or with [room] the microphone there, with at most about 140 ms of delay of its own. */
class Speaker(private val context: Context, private val session: Long, private val room: Boolean, private val focus: Focus) {
    private val unplugged = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) { Sound.hushed = true }
    }

    fun start() {
        Sound.hushed = false
        thread(name = if (room) "microphone" else "sound") {
            context.registerReceiver(unplugged, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY), Context.RECEIVER_NOT_EXPORTED)
            try {
                android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_AUDIO)
                run()
            } catch (e: Exception) {
                Log.w("TwinManagerServer", "sound", e) // the picture goes on
            } finally {
                track?.release()
                focus.leave(this)
                context.unregisterReceiver(unplugged)
            }
        }
    }

    private var track: AudioTrack? = null
    private var playing = false
    private var written = 0

    private fun open(): AudioTrack {
        val format = AudioFormat.Builder().setSampleRate(RATE).setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build()
        val least = AudioTrack.getMinBufferSize(RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT)
        return AudioTrack.Builder().setAudioAttributes(Focus.USAGE).setAudioFormat(format).setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(maxOf(least, 100 * MS * 4)).build().apply {
                setBufferSizeInFrames(100 * MS)
                // Some is collected first, so that an uneven connection does not crackle.
                setStartThresholdInFrames(60 * MS)
            }
    }
    private fun rest() {
        if (!playing) return
        track?.run { pause(); flush() }
        playing = false
        written = 0
    }
    private fun run() {
        val waiting = Backlog(40 * MS * 2)
        var last = 0L
        while (true) {
            val p = Core.sound(session, room, if (waiting.size > 0) 5 else 50) ?: return
            if (!(if (room) !Sound.hushed else Sound.on) || !Sound.visible) {
                waiting.clear()
                rest()
                focus.leave(this)
                continue
            }
            val now = System.nanoTime()
            if (p.isNotEmpty()) {
                last = now
                if (focus.allowed(this)) waiting.add(p) else {
                    waiting.clear()
                    rest()
                }
            }
            if (waiting.size == 0) {
                // Nothing is sent while it is quiet. What comes next is collected again before it starts.
                if (playing && (track!!.playbackHeadPosition >= written || now - last > 400_000_000)) rest()
                continue
            }
            val t = track ?: open().also { track = it }
            if (!playing) {
                t.play()
                playing = true
            }
            waiting.take { a, from, n ->
                val done = t.write(a, from, n, AudioTrack.WRITE_NON_BLOCKING)
                if (done < 0) {
                    // The output changed, for example to a headset.
                    t.release()
                    track = null
                    playing = false
                    written = 0
                }
                maxOf(done, 0).also { written += it / 2 }
            }
        }
    }

    private companion object {
        const val RATE = 48_000
        const val MS = RATE / 1000
    }
}
