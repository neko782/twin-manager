package app.twinmanager

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager

/** Turns sharing on after the phone was restarted, unless that is switched off in the app. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(c: Context, i: Intent) {
        if (i.action != Intent.ACTION_BOOT_COMPLETED || Core.error != null || !Core.now().autostart) return
        // Without the notification nobody could tell that sharing is on.
        if (c.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) ShareService.on(c)
    }
}
