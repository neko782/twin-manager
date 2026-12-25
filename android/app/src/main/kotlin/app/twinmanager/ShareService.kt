package app.twinmanager

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** Runs exactly while sharing is on, so there is always a notification with an off switch. */
class ShareService : Service() {
    private var capture: Capture? = null
    /** Kept between sessions only while requests are accepted automatically. */
    private var screen: Screen? = null
    /** The session [screen] was allowed for; 0: in advance. */
    private var screenFor = 0L
    /** The last session Android's screen dialog was shown for, and whether it was shown in advance. */
    private var askedFor = 0L
    private var askedAhead = false
    /** The dialog was answered with yes, [begin] is about to run. */
    private var coming = false
    /** What the dialog was last brought up for, see [wanted]. */
    private var opened: Long? = null
    private var asked = 0L
    /** Android's types for the microphone and camera this service runs with now, see [need]. */
    private var held = 0
    private var capturing = false
    /** Android remembers whether this was started while the app was on screen. */
    private var seen = false
    private var openedToHold = false
    private var room: Sound? = null
    private var camera: Camera? = null
    private var usedBy = 0L
    private val onStatus: (Status) -> Unit = ::update
    private val notifications by lazy { getSystemService(NotificationManager::class.java) }

    override fun onBind(i: Intent?) = null

    override fun onCreate() {
        super.onCreate()
        current = this
        notifications.createNotificationChannel(NotificationChannel("state", "Sharing status", NotificationManager.IMPORTANCE_LOW))
        notifications.createNotificationChannel(NotificationChannel("ask", "Requests", NotificationManager.IMPORTANCE_HIGH))
        foreground(Core.status)
        Core.run("enabled", true)
        Core.listen(onStatus)
    }

    override fun onStartCommand(i: Intent?, flags: Int, id: Int): Int {
        if (Ours.shown > 0) seen = true
        when (i?.action) {
            OFF -> Core.run("enabled", false)
            STOP -> Core.run("stop")
            PAUSE -> Core.run("paused", true)
            RESUME -> Core.run("paused", false)
            REVOKE -> Core.run("revoke")
            ASK_AGAIN -> Core.run("auto_accept", false)
            CAPTURE -> begin(i)
            HOLD -> hold()
        }
        return START_NOT_STICKY
    }

    /** Android only lets the screen be captured while the notification is there with this type. */
    @SuppressLint("InlinedApi") // Android 13 only compares the number with the manifest
    private fun foreground(s: Status) = startForeground(
        STATE, stateNotification(s),
        ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE or (if (capturing) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION else 0) or held,
    )

    private fun need(s: Status): Int {
        val x = s.live?.extras.orEmpty()
        return (if (Extra.MICROPHONE in x) ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE else 0) or
            if (Extra.CAMERA in x) ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA else 0
    }
    /** Something was accepted that Android only lets start while the app is on screen. */
    fun lacking(s: Status) = need(s) and held.inv() != 0
    private fun tryHold(s: Status) {
        val before = held
        held = need(s)
        if (held == before) return
        try {
            foreground(s)
        } catch (e: Exception) {
            Log.w("TwinManager", "not now", e)
            held = before
        }
    }
    /** The app is on screen, so it works now or not at all. */
    private fun hold() {
        val s = Core.now()
        tryHold(s)
        val l = s.live
        if (l != null && lacking(s)) for (x in l.extras) if (x != Extra.SHELL) Core.failed(l.id, x, "Android did not allow the $x")
        update(s)
    }
    /** Microphone and camera have their own switches, so they do not depend on [capture]. */
    private fun use(s: Status) {
        val l = s.live
        if (l == null || l.id != usedBy) {
            room?.stop()
            room = null
            camera?.stop()
            camera = null
            usedBy = l?.id ?: 0
        }
        // On Android 13 it would start and record nothing.
        if (need(s) and held.inv() == 0 || seen || Build.VERSION.SDK_INT >= 34) tryHold(s)
        if (l != null) {
            if (room == null && held and ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE != 0) room = Sound(this, null, l.id).also { it.start() }
            if (camera == null && held and ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA != 0) camera = Camera(this, l.id).also { it.start() }
        }
        if (!lacking(s)) openedToHold = false
        else if (!openedToHold) {
            openedToHold = true
            if (!PromptActivity.visible) PromptActivity.open(this)
            popUp({ lacking(Core.status) }) {
                val what = Core.status.live?.extras.orEmpty().filter { it != Extra.SHELL }.joinToString(" and ")
                tapFor("Tap to switch on the $what", "Android only allows that while Twin Manager is on the screen. ${Core.status.live?.peer} may use it.")
            }
        }
    }

    /** What Android's screen dialog has to be shown for now: a session, or 0 for the ones to come. */
    fun wanted(s: Status): Long? {
        val l = s.live
        return when {
            !s.enabled || coming || capture != null || screen != null -> null
            l != null -> l.id.takeIf { it != askedFor }
            else -> 0L.takeIf { s.autoAccept && !askedAhead && s.prompt == null }
        }
    }
    fun asking(what: Long) { if (what == 0L) askedAhead = true else askedFor = what }
    /** Asks in advance once more. */
    fun askAhead() {
        askedAhead = false
        opened = null
        update(Core.status)
    }

    private fun begin(i: Intent) {
        coming = false
        val session = i.getLongExtra("session", 0)
        val s = Core.now()
        // Consent for one session must not be used for another, unless requests are accepted automatically.
        if (capture != null || !s.autoAccept && (session == 0L || s.live?.id != session)) return
        try {
            capturing = true
            foreground(Core.status)
            val data = i.getParcelableExtra("data", Intent::class.java)!!
            val projection = getSystemService(MediaProjectionManager::class.java).getMediaProjection(i.getIntExtra("code", 0), data)!!
            screen?.release()
            screen = Screen(projection, ::lost).also { if (Core.status.live == null) it.prepare() }
            screenFor = session
            ready = true
        } catch (e: Exception) {
            drop(Core.status)
            Core.run("fail", "Screen capture failed: ${e.message}")
        }
        update(Core.status)
    }

    /** Android ended it, for example because the phone was locked, or someone did from the status bar. */
    private fun lost() {
        if (capture != null) Core.run("fail", "Sharing was stopped")
        capture?.stop()
        // Somebody may have ended it on purpose, so do not ask again right away.
        askedAhead = true
        drop(Core.status)
    }
    /** Gives the permission to see the screen back. */
    private fun drop(s: Status) {
        screen?.release()
        screen = null
        ready = false
        capturing = false
        foreground(s)
    }

    private fun update(s: Status) {
        val l = s.live
        if (capture != null && l?.id != capture?.session) {
            capture?.stop()
            capture = null
        }
        if (screen != null && capture == null) {
            if (!s.autoAccept && (l == null || l.id != screenFor)) drop(s)
            else if (l != null) capture = Capture(this, screen!!, l.id).also { it.start() }
        }
        if (!s.autoAccept) askedAhead = false
        // Core.status can lag behind the switch, so ask the core before shutting down.
        if (!s.enabled && !Core.now().enabled) {
            notifications.cancel(ASK)
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return
        }
        use(s)
        notifications.notify(STATE, stateNotification(s))
        val want = wanted(s)
        if (want == null) {
            opened = null
        } else if (want != opened) {
            opened = want
            if (!PromptActivity.visible) PromptActivity.open(this)
            popUp({ wanted(Core.status) == want }) { askForScreen(want) }
        }
        val p = s.prompt
        if (p == null) {
            asked = 0
            if (want == null && !lacking(s) || PromptActivity.visible) notifications.cancel(ASK)
        } else if (p.id != asked) {
            asked = p.id
            PromptActivity.open(this)
            popUp({ Core.status.prompt?.id == p.id }) { askByNotification(p) }
        } else if (PromptActivity.visible) {
            notifications.cancel(ASK)
        }
    }

    /** Android only lets the prompt come up by itself with one of the two permissions. */
    private fun popUp(still: () -> Boolean, otherwise: () -> Unit) {
        Handler(mainLooper).postDelayed({ if (current === this && still() && !PromptActivity.visible) otherwise() }, 900)
    }

    private fun askForScreen(session: Long) {
        val text = if (session == 0L) "Android has to ask you before Twin Manager can share the screen. Tap to answer now, so that later requests work without you."
        else "${Core.status.live?.peer} is connected, but Android has to ask you before the screen is shared. Tap to answer."
        tapFor("Android's permission is needed", text)
    }
    private fun tapFor(title: String, text: String) {
        notifications.notify(ASK, Notification.Builder(this, "ask")
            .setSmallIcon(R.drawable.ic_screen)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setContentIntent(PendingIntent.getActivity(this, 1, PromptActivity.intent(this), PendingIntent.FLAG_IMMUTABLE))
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
            .build())
    }

    private fun askByNotification(p: Prompt) {
            notifications.notify(ASK, Notification.Builder(this, "ask")
                .setSmallIcon(R.drawable.ic_screen)
                .setContentTitle(p.title)
                .setContentText("${p.text} Tap to answer.")
                .setStyle(Notification.BigTextStyle().bigText("${p.text}\n\nTap to answer."))
                .setContentIntent(PendingIntent.getActivity(this, 1, PromptActivity.intent(this), PendingIntent.FLAG_IMMUTABLE))
                .setOnlyAlertOnce(true)
                .setAutoCancel(true)
                .setTimeoutAfter(p.seconds * 1000 + 500)
                .setWhen(System.currentTimeMillis() + p.seconds * 1000)
                .setUsesChronometer(true)
                .setChronometerCountDown(true)
                .build())
    }

    private fun open() = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
    private fun action(text: String, what: String) = Notification.Action.Builder(
        null, text, PendingIntent.getService(this, 0, Intent(this, ShareService::class.java).setAction(what), PendingIntent.FLAG_IMMUTABLE),
    ).build()

    private fun stateNotification(s: Status): Notification {
        val l = s.live
        val b = Notification.Builder(this, "state")
            .setSmallIcon(R.drawable.ic_screen)
            .setOngoing(true)
            .setContentIntent(open())
            .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
        // Buttons here may only ever reduce access; anything that grants it needs the app.
        if (l == null) {
            b.setContentTitle("Sharing is on").setContentText(
                if (s.autoAccept) "Paired devices can ${s.covered()} without asking" else "Paired devices can ask to see your screen"
            ).addAction(action("Turn off", OFF))
            if (s.autoAccept) b.addAction(action("Ask me again", ASK_AGAIN))
        } else {
            b.setContentTitle(when {
                l.paused -> "Paused: ${l.peer} sees nothing"
                l.control -> "${l.peer} is controlling this phone"
                else -> "${l.peer} is watching your screen"
            })
            val more = listOfNotNull("Also using: ${l.uses}".takeIf { l.uses.isNotEmpty() }, "Requests are accepted automatically".takeIf { s.autoAccept })
            if (more.isNotEmpty()) b.setContentText(more.joinToString(" · "))
            b.addAction(action("Stop", STOP))
            b.addAction(if (l.paused) action("Resume", RESUME) else action("Pause", PAUSE))
            // Android shows three buttons. Stop and Take back switch accepting automatically off as well.
            if (l.control || l.uses.isNotEmpty()) b.addAction(action(if (l.uses.isEmpty()) "Take back control" else "Take back", REVOKE))
            else if (s.autoAccept) b.addAction(action("Ask me again", ASK_AGAIN))
        }
        return b.build()
    }

    override fun onDestroy() {
        Core.unlisten(onStatus)
        capture?.stop()
        capture = null
        room?.stop()
        camera?.stop()
        screen?.release()
        screen = null
        ready = false
        current = null
        Core.run("enabled", false)
        super.onDestroy()
    }

    companion object {
        var current: ShareService? = null
            private set
        /** Whether Android already allowed to capture the screen. The main screen follows it. */
        var ready by mutableStateOf(false)
            private set

        private const val STATE = 1
        private const val ASK = 2
        const val OFF = "off"
        const val STOP = "stop"
        const val PAUSE = "pause"
        const val RESUME = "resume"
        const val REVOKE = "revoke"
        const val ASK_AGAIN = "ask_again"
        const val CAPTURE = "capture"
        private const val HOLD = "hold"

        fun on(c: Context) { c.startForegroundService(Intent(c, ShareService::class.java)) }
        /** To be called while the app is on screen. */
        fun hold(c: Context) { c.startService(Intent(c, ShareService::class.java).setAction(HOLD)) }
        fun capture(c: Context, session: Long, code: Int, data: Intent) {
            current?.coming = true
            c.startService(Intent(c, ShareService::class.java).setAction(CAPTURE).putExtra("session", session).putExtra("code", code).putExtra("data", data))
        }
    }
}
