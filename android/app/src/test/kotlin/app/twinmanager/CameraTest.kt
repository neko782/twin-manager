package app.twinmanager

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

class CameraTest {
    /** 4 x 2 with a gap after each row, and colours that lie apart. */
    private val y = Plane(byteArrayOf(1, 2, 3, 4, 0, 5, 6, 7, 8), 5, 1)
    private val u = Plane(byteArrayOf(10, 0, 11), 4, 2)
    private val v = Plane(byteArrayOf(20, 0, 21), 4, 2)
    private fun turned(by: Int) = upright(y, u, v, 4, 2, by).map(Byte::toInt).toIntArray()

    @Test fun turnsPictures() {
        assertArrayEquals(intArrayOf(1, 2, 3, 4, 5, 6, 7, 8, 20, 10, 21, 11), turned(0))
        assertArrayEquals(intArrayOf(5, 1, 6, 2, 7, 3, 8, 4, 20, 10, 21, 11), turned(90))
        assertArrayEquals(intArrayOf(8, 7, 6, 5, 4, 3, 2, 1, 21, 11, 20, 10), turned(180))
        assertArrayEquals(intArrayOf(4, 8, 3, 7, 2, 6, 1, 5, 21, 11, 20, 10), turned(270))
    }
    @Test fun saysWhatIsCovered() {
        assertEquals("watch", Status(allowControl = false).covered())
        assertEquals("watch, control and run commands", Status(allowed = listOf(Extra.SHELL)).covered())
    }
}
