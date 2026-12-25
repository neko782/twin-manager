package app.twinmanager

import android.content.Context
import android.content.Intent
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay

/** A consent prompt on top of whatever app is open, followed by Android's own for the screen. */
class PromptActivity : ComponentActivity() {
    private var accepted = false
    private var projecting = false
        set(on) {
            field = on
            // Android's dialog is not a window of this app, but the other side must not answer it either.
            Ours.asking = on
        }
    /** What Android's dialog is being shown for, see [ShareService.wanted]. */
    private var askedFor = 0L
    private var holding = false
    /** Explains why Android is about to ask although nobody is connected. */
    private var ahead by mutableStateOf(false)
    private var controlReady by mutableStateOf(false)
    private val main = Handler(Looper.getMainLooper())
    private val onStatus: (Status) -> Unit = ::follow

    private val project = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        projecting = false
        val data = r.data
        if (r.resultCode == RESULT_OK && data != null) ShareService.capture(this, askedFor, r.resultCode, data)
        // Saying no also ends accepting automatically, or the next request would bring the dialog right back.
        else if (askedFor != 0L) Core.run(if (Core.now().autoAccept) "stop" else "fail", "The screen was not shared")
        follow(Core.now())
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        projecting = savedInstanceState?.getBoolean("projecting") ?: false
        askedFor = savedInstanceState?.getLong("asked_for") ?: 0
        enableEdgeToEdge()
        // Other apps may not draw over this.
        window.setHideOverlayWindows(true)
        setContent {
            Theme {
                val p = Core.status.prompt
                if (p != null) Prompt(p) else if (ahead) Ahead()
            }
        }
    }
    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean("projecting", projecting)
        outState.putLong("asked_for", askedFor)
    }
    override fun onStart() {
        super.onStart()
        visible = true
        Ours.shown++
        Core.listen(onStatus)
    }
    override fun onResume() {
        super.onResume()
        controlReady = ControlService.current != null
    }
    override fun onStop() {
        visible = false
        Ours.shown--
        Core.unlisten(onStatus)
        super.onStop()
    }
    override fun onDestroy() {
        if (isFinishing) projecting = false
        super.onDestroy()
    }

    private fun follow(s: Status) {
        val want = ShareService.current?.wanted(s)
        val lacking = ShareService.current?.lacking(s) == true
        if (lacking && !holding) {
            holding = true
            ShareService.hold(this)
            main.postDelayed({ holding = false; if (visible) follow(Core.now()) }, 600)
        }
        ahead = want == 0L && !projecting
        if (want != null && want != 0L && !projecting) {
            accepted = false
            ask(want)
        } else if (want == null && !lacking && s.prompt == null && !accepted && !projecting) {
            finish()
        }
    }
    /** Shows Android's own dialog, which nothing can or should get around. */
    private fun ask(what: Long) {
        ShareService.current?.asking(what)
        askedFor = what
        ahead = false
        projecting = true
        val m = getSystemService(MediaProjectionManager::class.java)
        project.launch(
            if (Build.VERSION.SDK_INT >= 34) m.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
            else m.createScreenCaptureIntent()
        )
    }
    private fun notAhead() {
        ShareService.current?.asking(0)
        follow(Core.now())
    }

    private fun answer(p: Prompt, yes: Boolean) {
        if (yes && p.ask == "view") {
            accepted = true
            main.postDelayed({ accepted = false; follow(Core.now()) }, 5000)
        }
        Core.run(if (yes) "yes" else "no", p.id)
    }

    @Composable
    private fun Prompt(p: Prompt) {
        // It can appear under a finger that was about to tap something else.
        var armed by remember(p.id) { mutableStateOf(false) }
        LaunchedEffect(p.id) { delay(700); armed = true }
        BackHandler { answer(p, false) }
        val blocked = p.ask == "control" && !controlReady
        Sheet(p.title) {
            Text(p.text)
            if (blocked) Text("To allow this, first switch on “Twin Manager control” under Accessibility in Android's settings.")
            Row(Modifier.align(Alignment.End), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton({ answer(p, false) }) { Text("Don't allow (${p.seconds})") }
                if (blocked) Button({ startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }) { Text("Open settings") }
                else Button({ answer(p, true) }, enabled = armed) { Text(p.yes) }
            }
        }
    }

    @Composable
    private fun Ahead() {
        var armed by remember { mutableStateOf(false) }
        LaunchedEffect(Unit) { delay(700); armed = true }
        BackHandler { notAhead() }
        Sheet("Allow screen sharing in advance?") {
            Text("Requests are accepted automatically, but Android wants to ask you itself before the screen can be shared. Answer now, and later requests work without you.")
            Text("Nothing is captured until a paired device connects. Android shows its sharing sign the whole time.")
            Row(Modifier.align(Alignment.End), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton({ notAhead() }) { Text("Not now") }
                Button({ ask(0) }, enabled = armed) { Text("Continue") }
            }
        }
    }

    @Composable
    private fun Sheet(title: String, content: @Composable ColumnScope.() -> Unit) {
        Box(Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp), Alignment.Center) {
            Surface(Modifier.widthIn(max = 420.dp).fillMaxWidth(), RoundedCornerShape(28.dp), tonalElevation = 6.dp) {
                Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
                    Text(title, style = MaterialTheme.typography.headlineSmall)
                    content()
                }
            }
        }
    }

    companion object {
        @Volatile var visible = false
            private set

        fun intent(c: Context): Intent = Intent(c, PromptActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        fun open(c: Context) {
            // An accessibility service may open windows while the app is in the background.
            val from = ControlService.current ?: c
            from.startActivity(intent(from))
        }
    }
}
