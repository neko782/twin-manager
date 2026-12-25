package app.twinmanager.server

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LogicTest {
    private val out = mutableListOf<Input>()
    private var wait: Long? = null
    /** 1000 x 500 on a screen of 1000 x 2000, so it starts at y = 750. */
    private val port = Viewport().apply { area(0f, 0f, 1000f, 2000f); video(2000, 1000) }
    private fun gestures(s: Style) = Gestures(port, 1f, 10f, { out += it }, { wait = it }, {}, {}).apply { style = s }
    private fun p(x: Int, y: Int) = Point(x.toFloat(), y.toFloat())
    private fun buttons() = out.filterIsInstance<Input.Button>().map { it.button to it.down }

    @Test fun mapsToThePicture() {
        assertEquals(Point(0f, 0f), port.toPicture(p(0, 750)))
        assertEquals(Point(0.5f, 0.5f), port.toPicture(p(500, 1000)))
        assertEquals(Point(1f, 1f), port.toPicture(p(2000, 5000)))
        assertFalse(port.near(p(500, 100), 30f))
        assertEquals(65535, Gestures.wire(1f))
    }

    @Test fun zoomKeepsThePlaceAndTheEdges() {
        val at = p(250, 1000)
        val before = port.toPicture(at)
        port.pinch(at, 3f)
        assertEquals(before.x, port.toPicture(at).x, 0.001f)
        port.pan(9999f, 0f)
        assertEquals(0f, port.x, 0.01f)
        port.pinch(at, 0.01f)
        assertEquals(1f, port.zoom, 0f)
        assertEquals(750f, port.y, 0.01f)
        // The same screen in another size keeps the zoom, a turned one does not.
        port.pinch(at, 2f)
        port.video(1500, 750)
        assertEquals(2f, port.zoom, 0f)
        port.video(750, 1500)
        assertEquals(1f, port.zoom, 0f)
    }

    @Test fun showsThePointer() {
        port.pinch(p(500, 1000), 4f)
        port.show(Point(1f, 1f))
        assertEquals(1000f, port.x + port.width, 0.01f)
    }

    @Test fun fingerIsAFinger() {
        val g = gestures(Style.FINGER)
        g.down(listOf(p(500, 1000)), 0)
        assertTrue(out.isEmpty())
        g.onTimer()
        assertEquals(Input.Button(32767, 32767, 0, true), out.last())
        g.move(listOf(p(600, 1000)), 100)
        assertEquals(Input.Move(39321, 32767), out.last())
        // Others do not disturb it.
        g.down(listOf(p(600, 1000), p(100, 900)), 110)
        g.up(listOf(p(600, 1000)), false, 120)
        g.up(listOf(), true, 130)
        assertEquals(Input.Button(39321, 32767, 0, false), out.last())
        assertEquals(3, out.size)
    }

    @Test fun pinchDoesNotTouch() {
        val g = gestures(Style.FINGER)
        g.down(listOf(p(400, 1000)), 0)
        g.down(listOf(p(400, 1000), p(600, 1000)), 30)
        assertEquals(null, wait)
        g.move(listOf(p(300, 1000), p(700, 1000)), 60)
        g.up(listOf(p(300, 1000)), false, 90)
        g.move(listOf(p(100, 1000)), 95)
        g.up(listOf(), true, 100)
        assertTrue(out.isEmpty())
        assertEquals(2f, port.zoom, 0.01f)
    }

    @Test fun mouseClicksDragsAndScrolls() {
        val g = gestures(Style.MOUSE)
        g.down(listOf(p(500, 1000)), 0)
        g.up(listOf(), true, 50)
        g.down(listOf(p(515, 1005)), 200)
        g.up(listOf(), true, 250)
        assertEquals(listOf(0 to true, 0 to false, 0 to true, 0 to false), buttons())
        assertEquals("both taps hit the same spot", 1, out.map { (it as Input.Button).x }.toSet().size)
        out.clear()
        g.down(listOf(p(500, 1000)), 1000)
        g.onTimer()
        g.move(listOf(p(600, 1000)), 1600)
        g.up(listOf(), true, 1700)
        assertEquals(listOf(1 to true, 1 to false), buttons())
        out.clear()
        g.down(listOf(p(500, 1000)), 2000)
        g.move(listOf(p(530, 1000)), 2020)
        g.cancel()
        assertEquals(listOf(0 to true, 0 to false), buttons())
        out.clear()
        g.down(listOf(p(400, 1000)), 3000)
        g.down(listOf(p(400, 1000), p(600, 1000)), 3010)
        g.move(listOf(p(400, 1040), p(600, 1040)), 3030)
        g.up(listOf(p(400, 1040)), false, 3040)
        g.up(listOf(), true, 3050)
        // Fingers down, page down: like turning the wheel up by one notch.
        assertEquals(listOf(Input.Wheel(32767, 32767, 0, 120)), out)
        out.clear()
        // Far beside the picture.
        g.down(listOf(p(500, 100)), 4000)
        g.up(listOf(), true, 4050)
        assertTrue(out.isEmpty())
    }

    @Test fun trackpad() {
        val g = gestures(Style.TRACKPAD)
        g.down(listOf(p(100, 1900)), 0)
        g.move(listOf(p(150, 1900)), 50)
        g.up(listOf(), true, 60)
        assertTrue(buttons().isEmpty() && g.pointer.x > 0.52f && g.pointer.y == 0.5f)
        val at = g.pointer
        g.down(listOf(p(900, 100)), 1000)
        g.up(listOf(), true, 1050)
        assertEquals(listOf(0 to true, 0 to false), buttons())
        assertEquals(at, g.pointer)
        out.clear()
        g.down(listOf(p(900, 100)), 2000)
        g.onTimer()
        g.move(listOf(p(860, 100)), 2600)
        g.up(listOf(), true, 2700)
        assertEquals(listOf(0 to true, 0 to false), buttons())
        out.clear()
        g.down(listOf(p(900, 100)), 3000)
        g.onTimer()
        g.up(listOf(), true, 3600)
        assertEquals(listOf(1 to true, 1 to false), buttons())
    }

    @Test fun stickyKeys() {
        var s = Sticky()
        val k = Keys({ s }, { s = it }) { out += it }
        s = s.tap(0)
        assertFalse(k.text("cx"))
        assertEquals(listOf(Input.Key("C", Mods(ctrl = true)), Input.Text("x")), out)
        out.clear()
        s = s.tap(0).tap(0).tap(1)
        k.key("F4")
        k.key("Tab")
        assertEquals(listOf(Input.Key("F4", Mods(ctrl = true, alt = true)), Input.Key("Tab", Mods(ctrl = true))), out)
        assertFalse(s.tap(0).mods.any)
    }

    @Test fun editsFollowTheKeyboard() {
        val k = Keys({ Sticky() }, {}) { out += it }
        val back = Input.Key("Backspace")
        assertTrue(k.edit("", "helo"))
        assertTrue(k.edit("helo", "hello"))
        assertEquals(listOf(Input.Text("helo"), back, Input.Text("lo")), out)
        out.clear()
        // Two emoji that share their first half; one character each.
        k.edit("a\uD83D\uDE00", "a\uD83D\uDE01")
        assertEquals(listOf(back, Input.Text("\uD83D\uDE01")), out)
        out.clear()
        assertTrue(k.edit("same", "same") && out.isEmpty())
        assertFalse(k.edit("", "a\nb"))
        assertEquals(listOf(Input.Text("a"), Input.Key("Enter"), Input.Text("b")), out)
    }

    @Test fun oldSoundIsDropped() {
        val b = Backlog(10)
        repeat(4) { n -> b.add(ShortArray(4) { n.toShort() }) }
        assertEquals(8, b.size)
        b.take { a, from, n -> assertArrayEquals(shortArrayOf(2, 2, 2, 2), a.copyOfRange(from, from + n)); 2 }
        assertEquals(6, b.size)
        b.take { _, from, n -> assertEquals(2 to 2, from to n); 2 }
        b.take { a, _, _ -> assertEquals(3, a[0].toInt()); 4 }
        assertTrue(b.size == 0)
    }

    @Test fun findsParameterSets() {
        val d = byteArrayOf(0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 8, 0, 0, 0, 1, 0x65, 1, 2, 3)
        val s = parameterSets(Codecs.H264, d)
        assertEquals(2, s.size)
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x67, 9), s[0])
        assertArrayEquals(byteArrayOf(0, 0, 0, 1, 0x68, 8), s[1])
        val h = byteArrayOf(0, 0, 0, 1, 0x40, 1, 5, 0, 0, 0, 1, 0x42, 1, 6, 0, 0, 0, 1, 0x44, 1, 7, 0, 0, 1, 0x26, 1, 8)
        assertArrayEquals(h.copyOf(21), parameterSets(Codecs.HEVC, h).single())
        assertTrue(parameterSets(Codecs.AV1, d).isEmpty())
    }
}
