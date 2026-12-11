package io.github.micheljung.tagmail

import TagmailVersion
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class TagmailVersionTest {
    @Test
    fun finalsGet99() {
        assertEquals(800499, TagmailVersion.code("0.8.4"))
        assertEquals(100200099, TagmailVersion.code("1.2.0"))
    }

    @Test
    fun numericPrereleasesSortBelowTheFinal() {
        assertEquals(100200001, TagmailVersion.code("1.2.0-1"))
        assertEquals(100200098, TagmailVersion.code("1.2.0-98"))
    }

    @Test
    fun unsetIsAnUncheckedDevBuild() {
        assertEquals(1, TagmailVersion.code(null))
        assertEquals("0.0.0-dev", TagmailVersion.name(null))
        assertEquals("0.8.4", TagmailVersion.name("0.8.4"))
    }

    @Test
    fun otherShapesAreRejected() {
        for (bad in listOf("1.2.0-99", "1.2.0-rc1", "1.2.0+build", "v1.2.0", "1.2", "1.2.0-", "01.2.0", "1.1000.0", "22.0.0", "0.0.0-dev")) {
            assertThrows(bad, IllegalArgumentException::class.java) { TagmailVersion.code(bad) }
        }
    }
}
