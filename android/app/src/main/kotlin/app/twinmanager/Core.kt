package app.twinmanager

import android.app.Application
import android.content.ComponentName
import android.content.Context
import android.os.Build
import android.provider.Settings
import android.service.quicksettings.TileService
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONObject
import kotlin.concurrent.thread

data class Prompt(val id: Long, val ask: String, val title: String, val text: String, val yes: String, val seconds: Long)
data class Live(val id: Long, val peer: String, val control: Boolean, val paused: Boolean, val sound: Boolean)
data class Peer(val key: String, val name: String)
/** state: none, checking, up_to_date, check_failed, available, downloading, ready or failed. */
data class Update(val state: String, val version: String, val notes: String, val percent: Int, val path: String, val error: String)
data class Status(
    val enabled: Boolean = false,
    val online: Boolean = false,
    val allowControl: Boolean = true,
    val autostart: Boolean = true,
    val shareSound: Boolean = true,
    val autoAccept: Boolean = false,
    /** Restarts of the phone that [autoAccept] still survives. */
    val autoRestarts: Int = 0,
    val code: String? = null,
    val codeSeconds: Long = 0,
    val prompt: Prompt? = null,
    val live: Live? = null,
    val devices: List<Peer> = emptyList(),
    val message: String = "",
    val update: Update? = null,
)

data class Plan(val ready: Boolean, val paused: Boolean, val key: Boolean, val codec: Int, val bps: Int, val percent: Int, val fps: Int)

/** The Rust core. Every permission decision is made there. */
object Core {
    init { System.loadLibrary("twin_android") }

    private external fun nInit(context: Context, dir: String, name: String, boot: String): String?
    private external fun nStatus(): String?
    private external fun nUpdate(): String?
    private external fun nVersion(): String
    private external fun nWait(ms: Int)
    private external fun nDo(what: String, arg: String)
    private external fun nFrame(session: Long, codec: Int, key: Boolean, w: Int, h: Int, data: ByteArray): Boolean
    private external fun nWantsSound(session: Long): Boolean
    private external fun nSound(session: Long, pcm: ShortArray, n: Int): Boolean
    private external fun nPlan(session: Long, wait: Int, out: IntArray): Boolean
    private external fun nEncoders(mask: Int)
    private external fun nCodecFailed(session: Long, codec: Int): Boolean
    private external fun nInput(ms: Int): String?

    val version by lazy { nVersion() }
    var status by mutableStateOf(Status())
        private set
    var error by mutableStateOf<String?>(null)
        private set
    private val listeners = java.util.concurrent.CopyOnWriteArraySet<(Status) -> Unit>()

    fun start(app: Application) {
        val name = Settings.Global.getString(app.contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL
        val boot = Settings.Global.getString(app.contentResolver, Settings.Global.BOOT_COUNT).orEmpty()
        error = nInit(app, app.filesDir.resolve("core").path, name, boot)
        if (error != null) return
        nEncoders(Codecs.hardwareMask())
        run("can_control", false) // until ControlService runs
        status = read()
        val main = android.os.Handler(app.mainLooper)
        thread(name = "status", isDaemon = true) {
            // Not `status`: that is updated later, on the main thread.
            var s = status
            while (true) {
                // Tick once a second while a countdown is on screen.
                nWait(if (s.prompt != null || s.code != null) 1000 else 60_000)
                s = read()
                val now = s
                main.post {
                    if (now != status) {
                        status = now
                        listeners.forEach { it(now) }
                    }
                }
            }
        }
        thread(name = "input", isDaemon = true) {
            while (true) nInput(1000)?.let { json ->
                main.post { ControlService.current?.perform(JSONObject(json)) }
            }
        }
        var installed: String? = null
        listeners += {
            // The download was asked for with a tap; installing waits for a running session to end.
            val u = it.update
            if (u?.state != "ready") installed = null
            else if (it.live == null && it.prompt == null && installed != u.path) {
                installed = u.path
                thread(name = "install") { Installer.install(app, u.path) }
            }
        }
        listeners += {
            TileService.requestListeningState(app, ComponentName(app, SwitchTile::class.java))
        }
    }

    fun listen(l: (Status) -> Unit) { listeners += l; l(status) }
    fun unlisten(l: (Status) -> Unit) { listeners -= l }

    fun run(what: String, arg: Any = "") = nDo(what, arg.toString())
    fun frame(session: Long, codec: Int, key: Boolean, w: Int, h: Int, data: ByteArray) = nFrame(session, codec, key, w, h, data)
    fun wantsSound(session: Long) = nWantsSound(session)
    /** False: stop capturing sound. */
    fun sound(session: Long, pcm: ShortArray, n: Int) = nSound(session, pcm, n)
    /** What to capture next; null once the session is over. */
    fun plan(session: Long, wait: Int): Plan? {
        val v = IntArray(7)
        return if (nPlan(session, wait, v)) Plan(v[0] == 1, v[1] == 1, v[2] == 1, v[3], v[4], v[5], v[6]) else null
    }
    fun codecFailed(session: Long, codec: Int) = nCodecFailed(session, codec)
    /** Asks the core directly instead of the possibly older [status]. */
    fun now() = read()

    private fun read(): Status {
        val j = JSONObject(nStatus() ?: return Status())
        val devices = j.getJSONArray("devices")
        return Status(
            j.getBoolean("enabled"), j.getBoolean("online"), j.getBoolean("allow_control"), j.getBoolean("autostart"),
            j.getBoolean("share_sound"), j.getBoolean("auto_accept"), j.getInt("auto_accept_restarts"),
            if (j.isNull("pairing_code")) null else j.getString("pairing_code"), j.getLong("pairing_seconds"),
            j.optJSONObject("prompt")?.run {
                Prompt(getLong("id"), getString("ask"), getString("title"), getString("text"), getString("yes"), getLong("seconds_left"))
            },
            j.optJSONObject("live")?.run { Live(getLong("id"), getString("peer"), getBoolean("control"), getBoolean("paused"), getBoolean("sound")) },
            List(devices.length()) { devices.getJSONObject(it).run { Peer(getString("key"), getString("name")) } },
            j.getString("message"),
            nUpdate()?.let { JSONObject(it) }?.takeIf { it.getString("state") != "none" }?.run {
                Update(getString("state"), optString("version"), optString("notes"), optInt("percent"), optString("path"), optString("error"))
            },
        )
    }
}

class App : Application() {
    override fun onCreate() {
        super.onCreate()
        Core.start(this)
    }
}
