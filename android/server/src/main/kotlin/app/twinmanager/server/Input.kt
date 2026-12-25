package app.twinmanager.server

import android.view.KeyEvent

data class Mods(val ctrl: Boolean = false, val alt: Boolean = false, val shift: Boolean = false, val win: Boolean = false) {
    val any get() = ctrl || alt || shift || win
    operator fun plus(o: Mods) = Mods(ctrl || o.ctrl, alt || o.alt, shift || o.shift, win || o.win)
}

/** See InputEvent in the core. Coordinates are 0..65535. */
sealed interface Input {
    data class Move(val x: Int, val y: Int) : Input
    data class Button(val x: Int, val y: Int, val button: Int, val down: Boolean) : Input
    data class Wheel(val x: Int, val y: Int, val dx: Int, val dy: Int) : Input
    data class Key(val key: String, val mods: Mods = Mods()) : Input
    data class Text(val s: String) : Input
}

/** Ctrl, Alt, Shift and Win on screen: one tap is for the next key, a second one keeps it, a third lets go. */
data class Sticky(val levels: List<Int> = listOf(0, 0, 0, 0)) {
    val mods get() = Mods(levels[0] > 0, levels[1] > 0, levels[2] > 0, levels[3] > 0)
    fun tap(i: Int) = Sticky(levels.mapIndexed { n, l -> if (n == i) (l + 1) % 3 else l })
    fun used() = Sticky(levels.map { if (it == 1) 0 else it })
}

/** Everything typed goes through here, so that the sticky keys apply to it. */
class Keys(private val sticky: () -> Sticky, private val used: (Sticky) -> Unit, private val send: (Input) -> Unit) {
    fun key(name: String, mods: Mods = Mods()) {
        val s = sticky()
        send(Input.Key(name, s.mods + mods))
        if (s != s.used()) used(s.used())
    }

    /** False: at least a part became a shortcut or a key, so it is not text over there. */
    fun text(t: String): Boolean {
        var plain = true
        val rest = StringBuilder()
        fun flush() {
            if (rest.isNotEmpty()) send(Input.Text(rest.toString()))
            rest.clear()
        }
        t.forEach { c ->
            val name = when (c) {
                '\n' -> "Enter"
                '\t' -> "Tab"
                else -> if (sticky().mods.any) charKey(c) else null
            }
            if (name == null) rest.append(c)
            else {
                flush()
                key(name)
                plain = false
            }
        }
        flush()
        return plain
    }

    /** Changes the remote text from [old] to [new]; its cursor is at the end of [old]. Returns like [text]. */
    fun edit(old: String, new: String): Boolean {
        var same = old.commonPrefixWith(new).length
        if (same > 0 && old.getOrNull(same - 1)?.isHighSurrogate() == true) same--
        repeat(old.codePointCount(same, old.length)) { send(Input.Key("Backspace")) }
        return text(new.substring(same))
    }

    companion object {
        fun charKey(c: Char): String? = when (c) {
            in 'a'..'z' -> c.uppercase()
            in 'A'..'Z', in '0'..'9' -> c.toString()
            ' ' -> "Space"
            '+', '=' -> "Plus"
            '-' -> "Minus"
            ',' -> "Comma"
            '.' -> "Period"
            else -> null
        }

        fun codeKey(code: Int): String? = when (code) {
            in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> ('A' + (code - KeyEvent.KEYCODE_A)).toString()
            in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> ('0' + (code - KeyEvent.KEYCODE_0)).toString()
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> "F${code - KeyEvent.KEYCODE_F1 + 1}"
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> "Enter"
            KeyEvent.KEYCODE_DEL -> "Backspace"
            KeyEvent.KEYCODE_FORWARD_DEL -> "Delete"
            KeyEvent.KEYCODE_TAB -> "Tab"
            KeyEvent.KEYCODE_ESCAPE -> "Escape"
            KeyEvent.KEYCODE_SPACE -> "Space"
            KeyEvent.KEYCODE_INSERT -> "Insert"
            KeyEvent.KEYCODE_MOVE_HOME -> "Home"
            KeyEvent.KEYCODE_MOVE_END -> "End"
            KeyEvent.KEYCODE_PAGE_UP -> "PageUp"
            KeyEvent.KEYCODE_PAGE_DOWN -> "PageDown"
            KeyEvent.KEYCODE_DPAD_UP -> "Up"
            KeyEvent.KEYCODE_DPAD_DOWN -> "Down"
            KeyEvent.KEYCODE_DPAD_LEFT -> "Left"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "Right"
            KeyEvent.KEYCODE_PLUS, KeyEvent.KEYCODE_EQUALS -> "Plus"
            KeyEvent.KEYCODE_MINUS -> "Minus"
            KeyEvent.KEYCODE_COMMA -> "Comma"
            KeyEvent.KEYCODE_PERIOD -> "Period"
            else -> null
        }
    }
}
