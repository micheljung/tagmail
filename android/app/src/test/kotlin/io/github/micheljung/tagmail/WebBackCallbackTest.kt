package io.github.micheljung.tagmail

import androidx.activity.OnBackPressedDispatcher
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class WebBackCallbackTest {
    private class FakeHistory(var depth: Int) : WebBackCallback.History {
        override fun canGoBack() = depth > 0
        override fun goBack() {
            depth--
        }
    }

    @Test
    fun backWalksHistoryThenLeaves() {
        val history = FakeHistory(2)
        var finished = 0
        var fallback = 0
        val dispatcher = OnBackPressedDispatcher { fallback++ }
        val callback = WebBackCallback(history) { finished++ }
        dispatcher.addCallback(callback)

        dispatcher.onBackPressed()
        dispatcher.onBackPressed()
        assertEquals(0, history.depth)
        assertEquals(0, finished)

        dispatcher.onBackPressed()
        assertEquals(1, finished)
        assertFalse(callback.isEnabled)
    }

    @Test
    fun syncDisablesAtTheRootForPredictiveBack() {
        val history = FakeHistory(0)
        val callback = WebBackCallback(history) {}
        callback.sync()
        assertFalse(callback.isEnabled)
        history.depth = 1
        callback.sync()
        assertTrue(callback.isEnabled)
    }

    @Test
    fun disabledAtRootFallsBackToTheSystem() {
        var fallback = 0
        val dispatcher = OnBackPressedDispatcher { fallback++ }
        val callback = WebBackCallback(FakeHistory(0)) {}
        dispatcher.addCallback(callback)
        callback.sync()
        dispatcher.onBackPressed()
        assertEquals(1, fallback)
    }
}
