package app.twinmanager

import android.Manifest
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import android.os.PersistableBundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

/** Whether any window of this app is showing. Remote input is ignored then. */
object Ours {
    @Volatile var shown = 0
    val visible get() = shown > 0
}

@Composable
fun Theme(content: @Composable () -> Unit) {
    val c = if (isSystemInDarkTheme()) darkColorScheme(primary = Color(0xFF2DD4BF), onPrimary = Color(0xFF042F2E))
    else lightColorScheme(primary = Color(0xFF0F766E), onPrimary = Color.White)
    MaterialTheme(c, content = content)
}

class MainActivity : ComponentActivity() {
    private val controlReady get() = ControlService.current != null
    private var canNotify by mutableStateOf(false)
    private var overlays by mutableStateOf(false)
    /** Sharing is on from the start. Not after a rotation, which would undo switching it off. */
    private var turnOn = false
    private val canPopUp get() = controlReady || overlays

    private val notify = registerForActivityResult(ActivityResultContracts.RequestPermission()) {
        canNotify = it
        ShareService.on(this)
    }
    override fun onCreate(b: Bundle?) {
        super.onCreate(b)
        turnOn = b == null || !started
        started = true
        enableEdgeToEdge()
        setContent { Theme { Surface(Modifier.fillMaxSize()) { Screen() } } }
    }
    override fun onStart() {
        super.onStart()
        Ours.shown++
    }
    override fun onResume() {
        super.onResume()
        overlays = Settings.canDrawOverlays(this)
        canNotify = checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        if (turnOn) {
            turnOn = false
            if (Core.error == null && !Core.now().enabled) setSharing(true)
        }
    }
    override fun onStop() {
        Ours.shown--
        super.onStop()
    }

    private companion object {
        /** Whether the app was opened before in this process. */
        var started = false
    }

    private fun setSharing(on: Boolean) {
        if (!on) Core.run("enabled", false)
        else if (canNotify) ShareService.on(this)
        else notify.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun copy(code: String) {
        val clip = ClipData.newPlainText("Pairing code", code)
        clip.description.extras = PersistableBundle().apply { putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true) }
        getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
    }
    private fun send(code: String) = startActivity(
        Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, code), "Send pairing code")
    )

    @Composable
    private fun Toggle(title: String, detail: String, on: Boolean, change: (Boolean) -> Unit) {
        Row(Modifier.fillMaxWidth().toggleable(on, role = Role.Switch, onValueChange = change), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f).padding(end = 16.dp)) {
                Text(title, style = MaterialTheme.typography.titleMedium)
                Text(detail, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Switch(on, null)
        }
    }

    @OptIn(ExperimentalLayoutApi::class)
    @Composable
    private fun Screen() {
        val s = Core.status
        var removing by remember { mutableStateOf<Peer?>(null) }
        Column(
            Modifier.verticalScroll(rememberScrollState()).safeDrawingPadding().padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            Text("Twin Manager", style = MaterialTheme.typography.headlineMedium)
            Core.error?.let { Text("Could not start: $it", color = MaterialTheme.colorScheme.error); return@Column }

            Toggle(
                if (s.enabled) "Sharing is on" else "Sharing is off",
                when {
                    !s.enabled -> "Nobody can connect or ask to connect."
                    !s.online -> "Connecting to the internet…"
                    else -> "Paired devices can ask to see this screen. You are asked every time."
                }, s.enabled, ::setSharing,
            )
            if (s.enabled && !canNotify) Text("Notifications are off, so you only see requests while this app is open.", color = MaterialTheme.colorScheme.error)

            s.update?.let { u ->
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("Version ${u.version} is available", fontWeight = FontWeight.Bold)
                        if (u.notes.isNotEmpty()) Text(u.notes)
                        when (u.state) {
                            "downloading" -> LinearProgressIndicator({ u.percent / 100f }, Modifier.fillMaxWidth())
                            "ready" -> Text(if (s.live == null) "Installing…" else "Installs when sharing ends.")
                            else -> {
                                if (u.error.isNotEmpty()) Text(u.error, color = MaterialTheme.colorScheme.error)
                                Text("The app closes to update. Open it again afterwards.")
                                Button({ Core.run("update") }, enabled = s.live == null) { Text(if (u.state == "failed") "Try again" else "Update") }
                            }
                        }
                    }
                }
            }

            if (!canPopUp) Column {
                Text("To let requests pop up over other apps, allow Twin Manager to display over other apps. Otherwise they arrive as notifications.")
                TextButton({ startActivity(Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:$packageName"))) }) { Text("Open settings") }
            }

            s.live?.let { l ->
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(when {
                            l.paused -> "Paused. ${l.peer} sees nothing."
                            l.control -> "${l.peer} is controlling this phone"
                            else -> "${l.peer} is watching your screen"
                        }, fontWeight = FontWeight.Bold)
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button({ Core.run("stop") }) { Text("Stop sharing") }
                            OutlinedButton({ Core.run("paused", !l.paused) }) { Text(if (l.paused) "Resume" else "Pause") }
                            if (l.control) OutlinedButton({ Core.run("revoke") }) { Text("Take back control") }
                        }
                    }
                }
            }
            if (s.message.isNotEmpty()) Text(s.message)

            Toggle("Allow control requests", "Let the other person ask to tap and type.", s.allowControl) { Core.run("allow_control", it) }
            if (s.allowControl && !controlReady) Column {
                Text("Control also needs “Twin Manager control” under Accessibility in Android's settings. Without it, others can only watch.")
                TextButton({ startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }) { Text("Open settings") }
            }
            Toggle("Start with the phone", "Turn sharing on after a restart, once the phone is unlocked.", s.autostart) { Core.run("autostart", it) }
            HorizontalDivider()

            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Pair a device", style = MaterialTheme.typography.titleMedium)
                val code = s.code
                if (code != null) {
                    Text("Send this code only to the person you trust. It works once.")
                    Text(code, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("Expires in %d:%02d".format(s.codeSeconds / 60, s.codeSeconds % 60), color = MaterialTheme.colorScheme.onSurfaceVariant)
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button({ send(code) }) { Text("Send") }
                        OutlinedButton({ copy(code) }) { Text("Copy") }
                        TextButton({ Core.run("cancel_pair") }) { Text("Cancel") }
                    }
                } else Button({ Core.run("pair") }, enabled = s.enabled && s.online) { Text("Create pairing code") }
                if (!s.enabled) Text("Turn sharing on first.", color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            HorizontalDivider()

            Column {
                Text("Paired devices", style = MaterialTheme.typography.titleMedium)
                if (s.devices.isEmpty()) Text("None yet.", color = MaterialTheme.colorScheme.onSurfaceVariant)
                s.devices.forEach { d ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(d.name, Modifier.weight(1f))
                        TextButton({ removing = d }) { Text("Remove") }
                    }
                }
            }
        }

        removing?.let { d ->
            AlertDialog(
                onDismissRequest = { removing = null },
                title = { Text("Remove ${d.name}?") },
                text = { Text("It will need a new pairing code to connect again.") },
                confirmButton = { TextButton({ Core.run("remove", d.key); removing = null }) { Text("Remove") } },
                dismissButton = { TextButton({ removing = null }) { Text("Cancel") } },
            )
        }
    }
}
