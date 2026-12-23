package app.twinmanager

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjectionManager
import android.os.Handler

/** Runs exactly while sharing is on, so there is always a notification with an off switch. */
class ShareService : Service() {
    private var capture: Capture? = null
    private var asked = 0L
    private val onStatus: (Status) -> Unit = ::update
    private val notifications by lazy { getSystemService(NotificationManager::class.java) }

    override fun onBind(i: Intent?) = null

    override fun onCreate() {
        super.onCreate()
        notifications.createNotificationChannel(NotificationChannel("state", "Sharing status", NotificationManager.IMPORTANCE_LOW))
        notifications.createNotificationChannel(NotificationChannel("ask", "Requests", NotificationManager.IMPORTANCE_HIGH))
        startForeground(STATE, stateNotification(Core.status), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        Core.run("enabled", true)
        Core.listen(onStatus)
    }

    override fun onStartCommand(i: Intent?, flags: Int, id: Int): Int {
        when (i?.action) {
            OFF -> Core.run("enabled", false)
            STOP -> Core.run("stop")
            PAUSE -> Core.run("paused", true)
            RESUME -> Core.run("paused", false)
            REVOKE -> Core.run("revoke")
            CAPTURE -> begin(i)
        }
        return START_NOT_STICKY
    }

    private fun begin(i: Intent) {
        val session = i.getLongExtra("session", 0)
        // Consent for one session must not be used for another.
        if (Core.now().live?.id != session || capture != null) return
        try {
            startForeground(
                STATE, stateNotification(Core.status),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION,
            )
            val data = i.getParcelableExtra("data", Intent::class.java)!!
            val projection = getSystemService(MediaProjectionManager::class.java).getMediaProjection(i.getIntExtra("code", 0), data)!!
            capture = Capture(this, projection, session).also { it.start() }
        } catch (e: Exception) {
            Core.run("fail", "Screen capture failed: ${e.message}")
        }
    }

    private fun update(s: Status) {
        if (capture != null && s.live?.id != capture?.session) {
            capture?.stop()
            capture = null
            // Drops the media projection permission again.
            startForeground(STATE, stateNotification(s), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        }
        // Core.status can lag behind the switch, so ask the core before shutting down.
        if (!s.enabled && !Core.now().enabled) {
            notifications.cancel(ASK)
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return
        }
        notifications.notify(STATE, stateNotification(s))
        val p = s.prompt
        if (p == null) {
            asked = 0
            notifications.cancel(ASK)
        } else if (p.id != asked) {
            asked = p.id
            PromptActivity.open(this)
            // Android only lets the prompt come up by itself with one of the two permissions.
            Handler(mainLooper).postDelayed({ if (Core.status.prompt?.id == p.id && !PromptActivity.visible) askByNotification(p) }, 900)
        } else if (PromptActivity.visible) {
            notifications.cancel(ASK)
        }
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
            b.setContentTitle("Sharing is on").setContentText("Paired devices can ask to see your screen").addAction(action("Turn off", OFF))
        } else {
            b.setContentTitle(when {
                l.paused -> "Paused: ${l.peer} sees nothing"
                l.control -> "${l.peer} is controlling this phone"
                else -> "${l.peer} is watching your screen"
            })
            b.addAction(action("Stop", STOP))
            b.addAction(if (l.paused) action("Resume", RESUME) else action("Pause", PAUSE))
            if (l.control) b.addAction(action("Take back control", REVOKE))
        }
        return b.build()
    }

    override fun onDestroy() {
        Core.unlisten(onStatus)
        capture?.stop()
        capture = null
        Core.run("enabled", false)
        super.onDestroy()
    }

    companion object {
        private const val STATE = 1
        private const val ASK = 2
        const val OFF = "off"
        const val STOP = "stop"
        const val PAUSE = "pause"
        const val RESUME = "resume"
        const val REVOKE = "revoke"
        const val CAPTURE = "capture"

        fun on(c: Context) { c.startForegroundService(Intent(c, ShareService::class.java)) }
        fun capture(c: Context, session: Long, code: Int, data: Intent) {
            c.startService(Intent(c, ShareService::class.java).setAction(CAPTURE).putExtra("session", session).putExtra("code", code).putExtra("data", data))
        }
    }
}
