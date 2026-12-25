package app.twinmanager

import android.Manifest
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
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
import androidx.core.content.edit
import androidx.core.net.toUri

/** Whether any window of this app is showing. Remote input is ignored then. */
object Ours {
    @Volatile var shown = 0
    /** Android's own question about the screen is open. */
    @Volatile var asking = false
    val visible get() = shown > 0 || asking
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

    /** Android's permission for the sound of other apps. */
    private var canHear by mutableStateOf(true)
    private var canSee by mutableStateOf(true)
    /** Android does not show its question about these any more, only its settings help. */
    private var blocked by mutableStateOf(emptySet<String>())
    private var explainSound by mutableStateOf(false)
    /** Sharing starts once the questions are answered. */
    private var turningOn = false
    private val prefs by lazy { getSharedPreferences("app", MODE_PRIVATE) }

    private val permissions = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { r ->
        look()
        blocked = blocked - r.keys + r.filter { !it.value && !shouldShowRequestPermissionRationale(it.key) }.keys
        finishTurningOn()
    }
    /** Asks for what is missing in one go. Whatever the answers are, sharing works. */
    private fun request(sound: Boolean) {
        val missing = buildList {
            if (!canNotify) add(Manifest.permission.POST_NOTIFICATIONS)
            if (sound && !canHear) add(Manifest.permission.RECORD_AUDIO)
        }
        if (missing.isEmpty()) finishTurningOn() else permissions.launch(missing.toTypedArray())
    }
    private fun finishTurningOn() {
        if (turningOn) ShareService.on(this)
        turningOn = false
    }
    private fun soundExplained(yes: Boolean) {
        explainSound = false
        prefs.edit { putBoolean("sound_explained", true) }
        request(yes)
    }
    private fun look() {
        canNotify = checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        canHear = Sound.allowed(this)
        canSee = Camera.allowed(this)
        if (canHear) blocked -= Manifest.permission.RECORD_AUDIO
        if (canSee) blocked -= Manifest.permission.CAMERA
        Core.sensors(this)
    }
    private fun allow(extras: List<String>, on: Boolean) {
        for (x in extras) Core.run(if (on) "allow_extra" else "forbid_extra", x)
        if (on) permit(extras)
    }
    /** Android's own permissions for them. */
    private fun permit(extras: List<String>) {
        val missing = listOfNotNull(
            Manifest.permission.RECORD_AUDIO.takeIf { !canHear && Extra.MICROPHONE in extras },
            Manifest.permission.CAMERA.takeIf { !canSee && Extra.CAMERA in extras },
        )
        if (missing.isNotEmpty()) permissions.launch(missing.toTypedArray())
    }
    private fun appSettings() = startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:$packageName".toUri()))

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        turnOn = savedInstanceState == null || !started
        started = true
        explainSound = savedInstanceState?.getBoolean("explain_sound") ?: false
        turningOn = savedInstanceState?.getBoolean("turning_on") ?: false
        enableEdgeToEdge()
        setContent { Theme { Surface(Modifier.fillMaxSize()) { Screen() } } }
    }
    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean("explain_sound", explainSound)
        outState.putBoolean("turning_on", turningOn)
    }
    override fun onStart() {
        super.onStart()
        Ours.shown++
    }
    override fun onResume() {
        super.onResume()
        overlays = Settings.canDrawOverlays(this)
        look()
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
        if (!on) return Core.run("enabled", false)
        turningOn = true
        val explain = Core.now().shareSound && !canHear && !prefs.getBoolean("sound_explained", false)
        // The question about sound comes along with the one about notifications, or while sharing already runs.
        if (canNotify) finishTurningOn()
        if (explain) explainSound = true else request(false)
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

    /** Cannot be overlooked while it is on. */
    @OptIn(ExperimentalLayoutApi::class)
    @Composable
    private fun AutoAccept(s: Status) {
        Card(Modifier.fillMaxWidth(), colors = CardDefaults.cardColors(MaterialTheme.colorScheme.errorContainer)) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Requests are accepted automatically", fontWeight = FontWeight.Bold)
                Text(if (s.autoRestarts > 0) "Stays on after the next restart of the phone and turns itself off at the one after that." else "Turns itself off at the next restart of the phone.")
                if (s.enabled && s.live == null) Text(
                    if (ShareService.ready) "Android's permission for the screen is there, so nobody has to be at the phone. Android takes it back at times, on newer versions whenever the phone is locked."
                    else "Android's permission for the screen is missing. The next request opens Android's question here, and somebody has to answer it. Android also takes the permission back at times, on newer versions whenever the phone is locked."
                )
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button({ Core.run("auto_accept", false) }) { Text("Ask me again") }
                    if (s.enabled && s.live == null && !ShareService.ready) OutlinedButton({ ShareService.current?.askAhead() }) { Text("Allow the screen now") }
                }
            }
        }
    }

    /** Each has its own switch, and one is for all three. */
    @Composable
    private fun Extras(s: Status) {
        val all = s.allowed.containsAll(Extra.ALL)
        Toggle(
            "Microphone, camera and commands",
            "Switches all three on or off. Paired devices can then ask for them, and you are asked each time, like for control.", all,
        ) { allow(Extra.ALL, it) }
        Column(Modifier.padding(start = 20.dp), verticalArrangement = Arrangement.spacedBy(20.dp)) {
            One(s, Extra.MICROPHONE, "Allow microphone requests", "They hear you and everything around this phone.", canHear, Manifest.permission.RECORD_AUDIO)
            One(s, Extra.CAMERA, "Allow camera requests", "They see what the front or back camera sees.", canSee, Manifest.permission.CAMERA)
            One(s, Extra.SHELL, "Allow command requests", "They can run commands with the rights of this app, not of the whole phone. That includes changing this app's settings.", true, "")
        }
    }
    @Composable
    private fun One(s: Status, x: String, title: String, detail: String, permitted: Boolean, permission: String) = Column {
        val on = x in s.allowed
        Toggle(title, detail, on) { allow(listOf(x), it) }
        if (on && !permitted) {
            Text("Android's permission for it is missing.", color = MaterialTheme.colorScheme.error)
            TextButton({ if (permission in blocked) appSettings() else permit(listOf(x)) }) { Text(if (permission in blocked) "Open settings" else "Allow") }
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
                    s.autoAccept -> "Paired devices can ${s.covered()} without asking."
                    else -> "Paired devices can ask to see this screen. You are asked every time."
                }, s.enabled, ::setSharing,
            )
            if (s.enabled && !canNotify) Text("Notifications are off, so you only see requests while this app is open.", color = MaterialTheme.colorScheme.error)

            if (s.autoAccept) AutoAccept(s)

            s.update?.takeIf { it.version.isNotEmpty() }?.let { u ->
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
                TextButton({ startActivity(Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, "package:$packageName".toUri())) }) { Text("Open settings") }
            }

            s.live?.let { l ->
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(when {
                            l.paused -> "Paused. ${l.peer} sees nothing."
                            l.control -> "${l.peer} is controlling this phone"
                            else -> "${l.peer} is watching your screen"
                        }, fontWeight = FontWeight.Bold)
                        if (l.sound && canHear && !l.paused) Text("Sound is shared too.")
                        if (l.uses.isNotEmpty()) Text("Also using: ${l.uses}")
                        if (l.command.isNotEmpty()) Text("Last command: ${l.command}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button({ Core.run("stop") }) { Text("Stop sharing") }
                            OutlinedButton({ Core.run("paused", !l.paused) }) { Text(if (l.paused) "Resume" else "Pause") }
                            if (l.control) OutlinedButton({ Core.run("revoke", "control") }) { Text("Take back control") }
                            for (x in l.extras) OutlinedButton({ Core.run("revoke", x) }) {
                                Text(when (x) { Extra.MICROPHONE -> "Stop microphone"; Extra.CAMERA -> "Stop camera"; else -> "Stop commands" })
                            }
                            if (Extra.CAMERA in l.extras) OutlinedButton({ Camera.back = !Camera.back }) { Text(if (Camera.back) "Use front camera" else "Use back camera") }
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
            Toggle("Share sound", "Let the other person hear what apps play. Not the microphone or calls, and some apps do not allow it.", s.shareSound) {
                Core.run("share_sound", it)
                if (it && !canHear) explainSound = true
            }
            if (s.shareSound && !canHear) Column {
                Text("Android's permission is missing, so only the picture is shared.")
                TextButton({
                    if (Manifest.permission.RECORD_AUDIO in blocked) appSettings() else explainSound = true
                }) { Text(if (Manifest.permission.RECORD_AUDIO in blocked) "Open settings" else "Allow") }
            }
            Extras(s)
            Toggle(
                "Accept requests automatically",
                "Paired devices can ${s.covered()} without asking. Pairing still asks. It stays on through one restart of the phone, then turns itself off. " +
                    "Stopping a session or taking anything back also turns it off.",
                s.autoAccept,
            ) { Core.run("auto_accept", it) }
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
            HorizontalDivider()

            Column {
                Text("Version ${Core.version}", style = MaterialTheme.typography.titleMedium)
                val u = s.update
                when (u?.state) {
                    "checking" -> Text("Looking for a new version…")
                    "up_to_date" -> Text("This is the newest version.")
                    "check_failed" -> Text(u.error, color = MaterialTheme.colorScheme.error)
                    null -> {}
                    else -> Text("Version ${u.version} is available, see above.")
                }
                TextButton({ Core.run("check_update") }, enabled = u?.state !in setOf("checking", "downloading", "ready")) { Text("Check for updates") }
            }
        }

        if (explainSound) AlertDialog(
            onDismissRequest = { soundExplained(false) },
            title = { Text("Share sound too?") },
            text = { Text("Android calls the permission for this “record audio”. This is only for the sound that apps play. The microphone has its own switch and is off unless you turn that on.") },
            confirmButton = { TextButton({ soundExplained(true) }) { Text("Continue") } },
            dismissButton = { TextButton({ Core.run("share_sound", false); soundExplained(false) }) { Text("Without sound") } },
        )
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
