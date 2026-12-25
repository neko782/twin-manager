package app.twinmanager.server

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp

private val Panel = Color(0xE6111817)

/** Touches on a panel must not reach the picture below. */
private fun Modifier.solid() = pointerInput(Unit) {}

/** Everything on top of the picture. Empty places let touches through to it. */
@Composable
fun SessionScreen(s: Session, live: Live?, remote: Remote, trackpad: (Boolean) -> Unit) {
    var open by rememberSaveable(s.id) { mutableStateOf(true) }
    var keys by rememberSaveable { mutableStateOf(true) }
    var asking by rememberSaveable(s.id) { mutableStateOf(false) }
    var leaving by rememberSaveable(s.id) { mutableStateOf(false) }
    BackHandler { if (s.accepted) leaving = true else Core.run("disconnect") }

    Box(Modifier.fillMaxSize()) {
        if (live?.player?.showing != true || s.paused) {
            // Opaque: what was there before must not stay visible.
            Column(
                Modifier.fillMaxSize().background(Color.Black).solid().padding(32.dp),
                Arrangement.spacedBy(24.dp, Alignment.CenterVertically), Alignment.CenterHorizontally,
            ) {
                Text(when {
                    !s.accepted -> "Waiting for ${s.name} to accept…"
                    s.paused -> "${s.name} paused sharing"
                    else -> "Waiting for the picture…"
                }, color = Color.LightGray, style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center)
                if (!s.accepted) OutlinedButton({ Core.run("disconnect") }) { Text("Cancel") }
            }
        }
        if (s.accepted) {
            Column(Modifier.align(Alignment.BottomCenter).fillMaxWidth().onSizeChanged { remote.covered = it.height }) {
                if (s.control && keys) KeyRow(s.android, remote)
                Spacer(Modifier.windowInsetsBottomHeight(WindowInsets.ime))
            }
            if (open) Bar(s, remote, keys, { keys = it }, trackpad, { asking = true }, { open = false }, { leaving = true }, Modifier.align(Alignment.TopCenter))
            else Handle(Modifier.align(Alignment.TopEnd)) { open = true }
        } else SideEffect { remote.covered = 0 }
    }

    if (asking) {
        var message by rememberSaveable { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = { asking = false },
            title = { Text("Ask for control?") },
            text = { MessageField(message) { message = it } },
            confirmButton = { TextButton({ Core.send(s.id, "request_control") { put("message", message) }; asking = false }) { Text("Ask") } },
            dismissButton = { TextButton({ asking = false }) { Text("Cancel") } },
        )
    }
    if (leaving) AlertDialog(
        onDismissRequest = { leaving = false },
        title = { Text("Disconnect from ${s.name}?") },
        confirmButton = { TextButton({ leaving = false; Core.run("disconnect") }) { Text("Disconnect") } },
        dismissButton = { TextButton({ leaving = false }) { Text("Stay") } },
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Bar(
    s: Session, remote: Remote, keys: Boolean, showKeys: (Boolean) -> Unit, trackpad: (Boolean) -> Unit,
    ask: () -> Unit, hide: () -> Unit, leave: () -> Unit, modifier: Modifier,
) {
    var pad by remember { mutableStateOf(remote.trackpad) }
    val typing = WindowInsets.isImeVisible
    Column(
        modifier.windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal))
            .padding(8.dp).widthIn(max = 720.dp).clip(RoundedCornerShape(16.dp)).background(Panel).solid().padding(start = 16.dp, end = 8.dp, bottom = 4.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(s.name, color = Color.White, fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                val note = if (s.asked) "Waiting for an answer about control…" else s.note
                if (note.isNotEmpty()) Text(note, color = Color.LightGray, style = MaterialTheme.typography.bodySmall)
            }
            TextButton(hide) { Text("Hide") }
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (s.control) {
                Toggle("Keyboard", typing) { remote.keyboard(!typing) }
                Toggle("Keys", keys) { showKeys(!keys) }
                Toggle("Trackpad", pad) { pad = !pad; trackpad(pad) }
            }
            Toggle("Sound", Sound.on) { Sound.toggle() }
            if (s.control) AssistChip({ Core.send(s.id, "release_control") }, { Text("Release control") })
            else AssistChip(ask, { Text("Ask for control") }, enabled = !s.asked && !s.paused)
            AssistChip(leave, { Text("Disconnect", color = MaterialTheme.colorScheme.error) })
        }
    }
}

@Composable
private fun Toggle(text: String, on: Boolean, change: () -> Unit) = FilterChip(on, change, { Text(text) })

/** Brings the bar back. Can be dragged out of the way. */
@Composable
private fun Handle(modifier: Modifier, open: () -> Unit) {
    var at by remember(LocalConfiguration.current.orientation) { mutableStateOf(Offset.Zero) }
    Box(
        modifier.safeDrawingPadding().padding(8.dp).offset { IntOffset(at.x.toInt(), at.y.toInt()) }.size(48.dp).clip(CircleShape).background(Color(0x99111817))
            .pointerInput(LocalConfiguration.current.orientation) {
                detectDragGestures { c, d ->
                    c.consume()
                    at += d
                }
            }
            .clickable(onClickLabel = "Show the bar", onClick = open),
        Alignment.Center,
    ) { Icon(painterResource(R.drawable.ic_watch), "Show the bar", Modifier.size(22.dp), Color.White) }
}

private val Arrows = listOf("←" to "Left", "↑" to "Up", "↓" to "Down", "→" to "Right")

@Composable
private fun KeyRow(android: Boolean, remote: Remote) {
    Row(
        Modifier.fillMaxWidth().background(Panel).solid().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
            .horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp),
        Arrangement.spacedBy(4.dp),
    ) {
        if (android) {
            Key("Back") { remote.key("Back") }
            Key("Home") { remote.key("HomeScreen") }
            Key("Recents") { remote.key("Recents") }
            Key("Enter") { remote.key("Enter") }
        } else {
            Key("Esc") { remote.key("Escape") }
            Key("Tab") { remote.key("Tab") }
            Key("Enter") { remote.key("Enter") }
            listOf("Ctrl", "Alt", "Shift", "Win").forEachIndexed { i, t ->
                // Bright while it stays pressed, pale while it is only for the next key.
                Key(t, remote.sticky.levels[i]) { remote.sticky = remote.sticky.tap(i) }
            }
            Key("Start") { remote.key("Win") }
            Key("Alt+F4") { remote.key("F4", Mods(alt = true)) }
        }
        Arrows.forEach { (t, k) -> Key(t) { remote.key(k) } }
        if (!android) Key("Del") { remote.key("Delete") }
    }
}

@Composable
private fun Key(text: String, level: Int = 0, press: () -> Unit) {
    val c = MaterialTheme.colorScheme
    val colors = when (level) {
        2 -> ButtonDefaults.textButtonColors(c.primary, c.onPrimary)
        1 -> ButtonDefaults.textButtonColors(c.primary.copy(alpha = 0.3f), Color.White)
        else -> ButtonDefaults.textButtonColors(contentColor = Color.White)
    }
    TextButton(press, Modifier.widthIn(min = 48.dp), colors = colors, contentPadding = PaddingValues(horizontal = 12.dp)) { Text(text) }
}
