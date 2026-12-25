package app.twinmanager.server

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.content.pm.PackageInstaller.SessionParams
import java.io.File

/** Hands a downloaded and checked update to Android, which also compares its signing key. */
object Installer {
    fun install(context: Context, path: String) {
        try {
            val file = File(path)
            val installer = context.packageManager.packageInstaller
            val id = installer.createSession(SessionParams(SessionParams.MODE_FULL_INSTALL).apply {
                setAppPackageName(context.packageName)
                setSize(file.length())
                // The person already tapped Update. Android still asks the first time.
                setRequireUserAction(SessionParams.USER_ACTION_NOT_REQUIRED)
            })
            installer.openSession(id).use { s ->
                s.openWrite("app", 0, file.length()).use { out ->
                    file.inputStream().use { it.copyTo(out) }
                    s.fsync(out)
                }
                val result = PendingIntent.getBroadcast(
                    context, id, Intent(context, InstallResult::class.java), PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
                )
                s.commit(result.intentSender)
            }
        } catch (e: Exception) {
            Core.run("update_failed", e.message ?: "Could not install")
        }
    }
}

class InstallResult : BroadcastReceiver() {
    override fun onReceive(context: Context, i: Intent) {
        when (i.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_SUCCESS -> {}
            PackageInstaller.STATUS_PENDING_USER_ACTION -> try {
                context.startActivity(i.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)!!.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            } catch (e: Exception) {
                Core.run("update_failed", "Open Twin Manager Server and try again")
            }
            PackageInstaller.STATUS_FAILURE_ABORTED -> Core.run("update_failed", "Not installed")
            else -> Core.run("update_failed", i.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "Could not install")
        }
    }
}
