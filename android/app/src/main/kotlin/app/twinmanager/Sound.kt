package app.twinmanager

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.projection.MediaProjection
import android.os.Process
import android.util.Log
import kotlin.concurrent.thread

/**
 * What other apps play, or without a [projection] what the microphone hears, which has to be allowed on its own.
 * Sound is an extra: whatever goes wrong here, the picture goes on. Apps can forbid it, and calls are never included.
 */
class Sound(private val context: Context, private val projection: MediaProjection?, private val session: Long) {
    private val room = projection == null
    @Volatile private var running = true

    fun start() {
        thread(name = if (room) "microphone" else "sound") {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
            // 20 ms of both channels.
            val pcm = ShortArray(1920)
            var failed = 0
            while (running && failed < 5) {
                if (!allowed(context) || !(if (room) Core.wantsMicrophone(session) else Core.wantsSound(session))) {
                    failed = 0
                    Thread.sleep(200)
                    continue
                }
                try {
                    record(pcm)
                    failed = 0
                } catch (e: Exception) {
                    if (running) Log.w("TwinManager", "sound", e)
                    failed++
                    if (room && failed == 5) {
                        Core.failed(session, Extra.MICROPHONE, "The microphone does not work: ${e.message}")
                        failed = 0
                    }
                    Thread.sleep(if (room) 200 else 1000)
                }
            }
        }
    }
    fun stop() { running = false }

    /** Returns once sound is not wanted any more. */
    private fun record(pcm: ShortArray) {
        val from = projection?.let {
            AudioPlaybackCaptureConfiguration.Builder(it)
                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                .addMatchingUsage(AudioAttributes.USAGE_GAME)
                .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                .build()
        }
        val format = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(48_000)
            .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
            .build()
        val least = AudioRecord.getMinBufferSize(48_000, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT)
        // Without the permission this throws, which is handled like any other failure.
        @Suppress("MissingPermission")
        val r = AudioRecord.Builder().setAudioFormat(format).setBufferSizeInBytes(maxOf(least, pcm.size * 2 * 4))
            .apply { if (from != null) setAudioPlaybackCaptureConfig(from) else setAudioSource(MediaRecorder.AudioSource.MIC) }.build()
        try {
            r.startRecording()
            check(r.recordingState == AudioRecord.RECORDSTATE_RECORDING) { "did not start" }
            while (running) {
                val n = r.read(pcm, 0, pcm.size)
                check(n >= 0) { "error $n" }
                if (!Core.sound(session, room, pcm, n)) return
            }
        } finally {
            r.release()
        }
    }

    companion object {
        fun allowed(c: Context) = c.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
    }
}
