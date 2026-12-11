package io.github.micheljung.tagmail

import org.junit.Assert.assertEquals
import org.junit.Test

class LoginRouteWatcherTest {
    @Test
    fun firesOnlyWhenLeavingLogin() {
        val w = LoginRouteWatcher()
        assertEquals(listOf(false, false, false, true, false, false, true),
            listOf("/inbox", "/login", "/login", "/inbox", "/thread/1", "/login/", "/").map(w::onPath))
    }

    @Test
    fun unknownPathsKeepState() {
        val w = LoginRouteWatcher()
        w.onPath("/login")
        assertEquals(false, w.onPath(null))
        assertEquals(true, w.onPath("/inbox"))
    }
}
