package app.twinmanager

import android.app.PendingIntent
import android.content.Intent
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/** Quick Settings: one tap turns everything off. Turning on opens the app. */
class SwitchTile : TileService() {
    override fun onStartListening() {
        val s = Core.now()
        qsTile?.apply {
            state = if (s.enabled) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
            label = "Twin Manager"
            subtitle = when {
                s.live != null -> "Being watched"
                s.enabled -> "Sharing is on"
                else -> "Off"
            }
            updateTile()
        }
    }

    override fun onClick() {
        if (Core.now().enabled) {
            Core.run("enabled", false)
            onStartListening()
        } else {
            val open = Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            if (android.os.Build.VERSION.SDK_INT >= 34) {
                startActivityAndCollapse(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
            } else {
                @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
                startActivityAndCollapse(open)
            }
        }
    }
}
