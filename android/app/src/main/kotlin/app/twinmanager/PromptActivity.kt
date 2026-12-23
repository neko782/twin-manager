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
    private var controlReady by mutableStateOf(false)
    private val main = Handler(Looper.getMainLooper())
    private val onStatus: (Status) -> Unit = ::follow

    private val project = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        projecting = false
        val data = r.data
        if (r.resultCode == RESULT_OK && data != null) ShareService.capture(this, askedFor, r.resultCode, data)
        else Core.run("fail", "The screen was not shared")
        follow(Core.now())
    }

    override fun onCreate(b: Bundle?) {
        super.onCreate(b)
        projecting = b?.getBoolean("projecting") ?: false
        enableEdgeToEdge()
        // Other apps may not draw over this.
        window.setHideOverlayWindows(true)
        setContent { Theme { Core.status.prompt?.let { Prompt(it) } } }
    }
    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        out.putBoolean("projecting", projecting)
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

    private fun follow(s: Status) {
        val l = s.live
        if (accepted && l != null && l.id != askedFor) {
            accepted = false
            askedFor = l.id
            projecting = true
            val m = getSystemService(MediaProjectionManager::class.java)
            project.launch(
                if (Build.VERSION.SDK_INT >= 34) m.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
                else m.createScreenCaptureIntent()
            )
        } else if (s.prompt == null && !accepted && !projecting) {
            finish()
        }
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
        Box(Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp), Alignment.Center) {
            Surface(Modifier.widthIn(max = 420.dp).fillMaxWidth(), RoundedCornerShape(28.dp), tonalElevation = 6.dp) {
                Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
                    Text(p.title, style = MaterialTheme.typography.headlineSmall)
                    Text(p.text)
                    if (blocked) Text("To allow this, first switch on “Twin Manager control” under Accessibility in Android's settings.")
                    Row(Modifier.align(Alignment.End), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        TextButton({ answer(p, false) }) { Text("Don't allow (${p.seconds})") }
                        if (blocked) Button({ startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }) { Text("Open settings") }
                        else Button({ answer(p, true) }, enabled = armed) { Text(p.yes) }
                    }
                }
            }
        }
    }

    companion object {
        /** Session that Android's screen dialog was already shown for. */
        private var askedFor = 0L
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
