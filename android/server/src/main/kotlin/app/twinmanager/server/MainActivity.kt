package app.twinmanager.server

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.media.AudioManager
import android.os.Bundle
import android.os.PersistableBundle
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.ComposeView
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.core.content.edit

@Composable
fun Theme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val c = if (dark) darkColorScheme(primary = Color(0xFF2DD4BF), onPrimary = Color(0xFF042F2E))
    else lightColorScheme(primary = Color(0xFF0F766E), onPrimary = Color.White)
    MaterialTheme(c, content = content)
}

class MainActivity : ComponentActivity() {
    override fun onCreate(b: Bundle?) {
        super.onCreate(b)
        enableEdgeToEdge()
        volumeControlStream = AudioManager.STREAM_MUSIC
        // The picture lies below everything Compose draws. It gets the touches that hit nothing there.
        val remote = Remote(this).apply { visibility = View.GONE }
        remote.trackpad = getPreferences(MODE_PRIVATE).getBoolean("trackpad", false)
        val front = ComposeView(this)
        setContentView(FrameLayout(this).apply {
            addView(remote)
            addView(front)
        })
        this.remote = remote
        front.setContent {
            val s = Core.state.session
            val live = Core.live
            val size = live?.player?.size
            LaunchedEffect(s, live) { remote.show(s, live) }
            LaunchedEffect(live, size) { size?.let { remote.size(it.first, it.second) } }
            LaunchedEffect(s != null) { full(s != null) }
            if (s == null) Theme { Surface(Modifier.fillMaxSize()) { Home() } }
            else Theme(true) { SessionScreen(s, live, remote, ::trackpad) }
        }
    }
    private lateinit var remote: Remote

    private fun trackpad(on: Boolean) {
        remote.trackpad = on
        getPreferences(MODE_PRIVATE).edit { putBoolean("trackpad", on) }
    }

    private fun full(on: Boolean) {
        remote.keepScreenOn = on
        window.insetsController?.run {
            systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            if (on) hide(WindowInsets.Type.systemBars()) else show(WindowInsets.Type.systemBars())
        }
    }
    override fun onWindowFocusChanged(on: Boolean) {
        super.onWindowFocusChanged(on)
        if (!on) remote.letGo()
        // Dialogs and the notification shade bring the bars back.
        else if (Core.state.session != null) full(true)
    }

    override fun onStart() {
        super.onStart()
        Core.visible(true)
    }
    override fun onStop() {
        remote.letGo()
        Core.visible(false)
        super.onStop()
    }
    override fun onDestroy() {
        remote.show(null, null)
        if (isFinishing) Core.run("disconnect")
        super.onDestroy()
    }

    @Composable
    private fun Home() {
        val s = Core.state
        var removing by remember { mutableStateOf<Peer?>(null) }
        Column(
            Modifier.verticalScroll(rememberScrollState()).safeDrawingPadding().padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            Text("Twin Manager Server", style = MaterialTheme.typography.headlineMedium)
            Core.error?.let { Text("Could not start: $it", color = MaterialTheme.colorScheme.error); return@Column }
            if (s.note.isNotEmpty()) Text(s.note, color = MaterialTheme.colorScheme.error)
            UpdateCard(s.update, s.pairing.busy || s.adding.busy)
            Devices(s.devices) { removing = it }
            HorizontalDivider()
            Pair(s.pairing)
            HorizontalDivider()
            // The others do not know this server yet.
            if (s.devices.any { !it.new }) {
                AddServer(s.adding)
                HorizontalDivider()
            }
            Name(s)
            HorizontalDivider()
            Version(s.update)
        }
        removing?.let { d ->
            AlertDialog(
                onDismissRequest = { removing = null },
                title = { Text("Remove ${d.name}?") },
                text = { Text("You will need a new pairing code to watch it again.") },
                confirmButton = { TextButton({ Core.run("remove", d.key); removing = null }) { Text("Remove") } },
                dismissButton = { TextButton({ removing = null }) { Text("Cancel") } },
            )
        }
    }

    @Composable
    private fun UpdateCard(u: Update, busy: Boolean) {
        if (u.state !in setOf("available", "downloading", "ready", "failed")) return
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Version ${u.version} is available", fontWeight = FontWeight.Bold)
                if (u.notes.isNotEmpty()) Text(u.notes)
                when (u.state) {
                    "downloading" -> LinearProgressIndicator({ u.percent / 100f }, Modifier.fillMaxWidth())
                    "ready" -> Text(if (busy) "Installs when pairing is done." else "Installing…")
                    else -> {
                        if (u.error.isNotEmpty()) Text(u.error, color = MaterialTheme.colorScheme.error)
                        Text("The app closes to update. Open it again afterwards.")
                        Button({ Core.run("update") }) { Text(if (u.state == "failed") "Try again" else "Update") }
                    }
                }
            }
        }
    }

    @Composable
    private fun Devices(devices: List<Peer>, remove: (Peer) -> Unit) {
        var message by rememberSaveable { mutableStateOf("") }
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Paired devices", style = MaterialTheme.typography.titleMedium)
            if (devices.isEmpty()) return@Column Hint("None yet. Pair one below.")
            MessageField(message) { message = it }
            devices.forEach { d ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(d.name)
                        if (d.new) Hint("Asks there once to pair")
                    }
                    TextButton({ remove(d) }) { Text("Remove") }
                    Button({ Core.connect(d.key, message) }) { Text("Ask to watch") }
                }
            }
        }
    }

    @Composable
    private fun Pair(p: Pairing) {
        var code by rememberSaveable { mutableStateOf("") }
        LaunchedEffect(p.paired) { if (p.paired != null) code = "" }
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Pair a device", style = MaterialTheme.typography.titleMedium)
            Text("On the other device: turn sharing on, tap “Create pairing code”, and send you the code. A code from another server adds all of its devices.")
            if (p.busy) {
                if (p.number.isEmpty()) Text("Connecting…")
                else {
                    Text("Waiting for them to accept. They should only do so if their screen shows this same number:")
                    Text(p.number, fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Bold, style = MaterialTheme.typography.headlineLarge)
                }
                LinearProgressIndicator(Modifier.fillMaxWidth())
                return@Column
            }
            OutlinedTextField(
                code, { code = it }, Modifier.fillMaxWidth(), label = { Text("Pairing code") }, maxLines = 4,
                textStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = KeyboardType.Ascii),
            )
            Button({ Core.run("pair", code) }, enabled = code.isNotBlank()) { Text("Pair") }
            p.paired?.let { Text("Paired with $it", color = MaterialTheme.colorScheme.primary) }
            p.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        }
    }

    @Composable
    private fun AddServer(a: Adding) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Add another server", style = MaterialTheme.typography.titleMedium)
            Text("Passes your paired devices on to Twin Manager on another computer or phone, so it needs no code from each of them.")
            when {
                a.number.isNotEmpty() -> {
                    Text("“${a.name}” entered the code. Only add it if its screen shows this same number:")
                    Text(a.number, fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Bold, style = MaterialTheme.typography.headlineLarge)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button({ Core.run("invite_answer", "yes") }) { Text("Add") }
                        TextButton({ Core.run("invite_answer", "no") }) { Text("Don't add") }
                    }
                }
                a.code.isNotEmpty() -> {
                    Text("Enter this code there under “Pair a device”. It works once, for ten minutes. Only give it to someone you trust with all of your devices.")
                    SelectionContainer { Text(a.code, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium) }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button({ copy(a.code) }) { Text("Copy code") }
                        TextButton({ Core.run("invite_cancel") }) { Text("Cancel") }
                    }
                }
                a.busy -> LinearProgressIndicator(Modifier.fillMaxWidth())
                else -> {
                    a.added?.let { Text("Added $it. Each device asks once when $it first connects.", color = MaterialTheme.colorScheme.primary) }
                    a.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    OutlinedButton({ Core.run("invite") }) { Text("Create code") }
                }
            }
        }
    }
    private fun copy(code: String) {
        val clip = ClipData.newPlainText("Twin Manager code", code)
        // Keeps it out of the preview Android shows.
        clip.description.extras = PersistableBundle().apply { putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true) }
        getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
    }

    @Composable
    private fun Name(s: State) {
        var name by rememberSaveable { mutableStateOf(s.alias) }
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Your name", style = MaterialTheme.typography.titleMedium)
            OutlinedTextField(
                name, { name = it.take(32); Core.run("alias", name) }, Modifier.fillMaxWidth(), placeholder = { Text(s.name) }, singleLine = true,
            )
            Hint("What others see when you ask. Devices you paired under another name show that one too, in brackets.")
        }
    }

    @Composable
    private fun Version(u: Update) {
        val version = remember { packageManager.getPackageInfo(packageName, 0).versionName }
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Version $version", style = MaterialTheme.typography.titleMedium)
            when (u.state) {
                "up_to_date" -> Hint("This is the newest version.")
                "check_failed" -> Text(u.error, color = MaterialTheme.colorScheme.error)
            }
            if (u.state in setOf("none", "checking", "up_to_date", "check_failed")) {
                OutlinedButton({ Core.run("check") }, enabled = u.state != "checking") { Text(if (u.state == "checking") "Checking…" else "Check for updates") }
            }
        }
    }
}

@Composable
private fun Hint(text: String) = Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)

/** Replaces the usual sentence in the other person's prompt. */
@Composable
fun MessageField(text: String, change: (String) -> Unit) = OutlinedTextField(
    text, { change(it.take(Core.MESSAGE_LIMIT)) }, Modifier.fillMaxWidth(), label = { Text("Your message (optional)") }, singleLine = true,
    supportingText = { Text("They see this instead of the usual sentence.") },
)
