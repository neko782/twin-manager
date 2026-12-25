package app.twinmanager.server

import android.app.Application
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONObject
import kotlin.concurrent.thread

/** [new]: it does not know this server yet and asks once. */
data class Peer(val key: String, val name: String, val new: Boolean)
/** Passing the devices on to another server. */
data class Adding(
    val busy: Boolean = false, val code: String = "", val name: String = "", val number: String = "", val added: String? = null, val error: String? = null,
)
data class Pairing(val busy: Boolean = false, val number: String = "", val paired: String? = null, val error: String? = null)
data class Session(
    val id: Long, val name: String, val accepted: Boolean, val android: Boolean,
    val control: Boolean, val asked: Boolean, val paused: Boolean, val note: String,
    /** Of [Extra]: what can be asked for, was asked for, and is allowed. */
    val offers: List<String>, val asking: List<String>, val extras: List<String>,
    val log: String, val folder: String, val running: Boolean,
)
/** What can be asked for besides control. */
object Extra {
    const val MICROPHONE = "microphone"
    const val CAMERA = "camera"
    const val SHELL = "shell"
    val ALL = listOf(MICROPHONE, CAMERA, SHELL)
}
/** state: none, checking, up_to_date, check_failed, available, downloading, ready or failed. */
data class Update(val state: String = "none", val version: String = "", val notes: String = "", val percent: Int = 0, val path: String = "", val error: String = "")
data class State(
    val devices: List<Peer> = emptyList(),
    val name: String = "",
    val alias: String = "",
    val note: String = "",
    val pairing: Pairing = Pairing(),
    val adding: Adding = Adding(),
    val session: Session? = null,
    val update: Update = Update(),
)

/** One encoded picture. */
class Picture(val data: ByteArray, val key: Boolean, val codec: Int, val w: Int, val h: Int)

/** The Rust core. It keeps the keys, connects and tells what is allowed. */
object Core {
    init { System.loadLibrary("twin_android_server") }

    private external fun nInit(context: Context, dir: String, name: String): String?
    private external fun nState(): String?
    private external fun nWait(ms: Int)
    private external fun nDo(what: String, arg: String)
    private external fun nConnect(key: String, message: String, mask: Int)
    private external fun nSend(session: Long, msg: String): Boolean
    private external fun nVideo(session: Long, ms: Int, out: IntArray): ByteArray?
    private external fun nSound(session: Long, room: Boolean, ms: Int): ShortArray?
    private external fun nCamera(session: Long, ms: Int): ByteArray?

    /** As in the core, which cuts off the rest. */
    const val MESSAGE_LIMIT = 160

    var state by mutableStateOf(State())
        private set
    var error by mutableStateOf<String?>(null)
        private set
    /** Picture and sound of the session, if there is one. */
    var live by mutableStateOf<Live?>(null)
        private set
    private val main = Handler(Looper.getMainLooper())
    private val leave = Runnable { nDo("disconnect", "Disconnected because the app was in the background") }

    fun start(app: Application) {
        val name = Settings.Global.getString(app.contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL
        error = nInit(app, app.filesDir.resolve("core").path, name)
        if (error != null) return
        state = read()
        thread(name = "state", isDaemon = true) {
            while (true) {
                nWait(60_000)
                val now = read()
                main.post { show(app, now) }
            }
        }
    }

    private var installed: String? = null
    private fun show(app: Application, now: State) {
        state = now
        if (live?.id != now.session?.id) live = now.session?.let { Live(app, it.id) }
        if (now.session?.paused == true) live?.player?.hide()
        if (now.session?.let { it.paused || Extra.CAMERA !in it.extras } != false) live?.hideCamera()
        // The download was asked for with a tap; installing waits until nothing is going on.
        val u = now.update
        if (u.state != "ready") installed = null
        else if (now.session == null && !now.pairing.busy && !now.adding.busy && installed != u.path) {
            installed = u.path
            thread(name = "install") { Installer.install(app, u.path) }
        }
    }

    /** Nobody should stay connected to a screen that is not being looked at. */
    fun visible(on: Boolean) {
        main.removeCallbacks(leave)
        if (!on) main.postDelayed(leave, 60_000)
        Sound.visible = on
    }

    fun run(what: String, arg: String = "") = nDo(what, arg)
    fun connect(key: String, message: String) {
        // Asking the system for its decoders can take a moment the first time.
        thread(name = "connect") { nConnect(key, message, Codecs.hardwareMask()) }
    }

    fun send(session: Long, type: String, fill: JSONObject.() -> Unit = {}) = nSend(session, JSONObject().put("t", type).apply(fill).toString())
    fun send(session: Long, i: Input) = send(session, "input") {
        put("e", JSONObject().apply {
            when (i) {
                is Input.Move -> put("k", "move").put("x", i.x).put("y", i.y)
                is Input.Button -> put("k", "button").put("x", i.x).put("y", i.y).put("button", i.button).put("down", i.down)
                is Input.Wheel -> put("k", "wheel").put("x", i.x).put("y", i.y).put("dx", i.dx).put("dy", i.dy)
                is Input.Key -> put("k", "key").put("key", i.key).put("ctrl", i.mods.ctrl).put("alt", i.mods.alt).put("shift", i.mods.shift).put("win", i.mods.win)
                is Input.Text -> put("k", "text").put("s", i.s)
            }
        })
    }

    /** Waits up to [ms] and then returns an empty picture. Null: the session is over. */
    fun video(session: Long, ms: Int): Picture? {
        val v = IntArray(4)
        return nVideo(session, ms, v)?.let { Picture(it, v[0] == 1, v[1], v[2], v[3]) }
    }
    /** [room]: from the microphone there. */
    fun sound(session: Long, room: Boolean, ms: Int) = nSound(session, room, ms)
    fun camera(session: Long, ms: Int) = nCamera(session, ms)

    private fun JSONObject.text(k: String) = if (isNull(k)) null else getString(k)
    private fun JSONObject.texts(k: String) = getJSONArray(k).run { List(length()) { getString(it) } }
    private fun read(): State {
        val j = JSONObject(nState() ?: return State())
        val devices = j.getJSONArray("devices")
        return State(
            List(devices.length()) { devices.getJSONObject(it).run { Peer(getString("key"), getString("name"), getBoolean("new")) } },
            j.getString("name"), j.getString("alias"), j.getString("note"),
            j.getJSONObject("pairing").run { Pairing(getBoolean("busy"), getString("number"), text("paired"), text("error")) },
            j.getJSONObject("adding").run {
                Adding(getBoolean("busy"), getString("code"), getString("name"), getString("number"), text("added"), text("error"))
            },
            j.optJSONObject("session")?.run {
                Session(
                    getLong("id"), getString("name"), getBoolean("accepted"), getBoolean("android"),
                    getBoolean("control"), getBoolean("asked"), getBoolean("paused"), getString("note"),
                    texts("offers"), texts("asking"), texts("extras"), getString("log"), getString("folder"), getBoolean("running"),
                )
            },
            j.getJSONObject("update").run {
                Update(getString("state"), optString("version"), optString("notes"), optInt("percent"), optString("path"), optString("error"))
            },
        )
    }
}

/** What runs while a session does. Its threads end by themselves when the session is over. */
class Live(context: Context, val id: Long) {
    val player = Player(id)
    /** The last picture from the camera there. */
    var camera by mutableStateOf<Bitmap?>(null)
        private set
    init {
        player.start()
        val focus = Focus(context)
        for (room in listOf(false, true)) Speaker(context, id, room, focus).start()
        thread(name = "camera") {
            while (true) {
                val p = Core.camera(id, 1000) ?: break
                if (p.isNotEmpty()) BitmapFactory.decodeByteArray(p, 0, p.size)?.let { camera = it }
            }
        }
    }
    fun hideCamera() { camera = null }
}

class App : Application() {
    override fun onCreate() {
        super.onCreate()
        Sound.load(this)
        Core.start(this)
    }
}
