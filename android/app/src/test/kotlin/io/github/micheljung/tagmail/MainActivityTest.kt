package io.github.micheljung.tagmail

import android.content.Intent
import android.net.Uri
import android.view.ViewGroup
import android.webkit.WebView
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf

@RunWith(RobolectricTestRunner::class)
class MainActivityTest {
    private val origin = BuildConfig.ORIGIN

    private fun loaded(intent: Intent): String? {
        val activity = Robolectric.buildActivity(MainActivity::class.java, intent).setup().get()
        val content = activity.findViewById<ViewGroup>(android.R.id.content)
        return shadowOf(content.getChildAt(0) as WebView).lastLoadedUrl
    }

    private fun main() = Intent(Intent.ACTION_MAIN)

    @Test
    fun launcherOpensTheOrigin() {
        assertEquals("$origin/", loaded(main()))
    }

    @Test
    fun notificationPathOpensInTheWebView() {
        assertEquals("$origin/thread/42", loaded(main().putExtra(MainActivity.EXTRA_URL, "/thread/42")))
        assertEquals("$origin/inbox", loaded(main().putExtra(MainActivity.EXTRA_URL, "/inbox")))
    }

    @Test
    fun foreignNotificationPathFallsBackToTheOrigin() {
        assertEquals("$origin/", loaded(main().putExtra(MainActivity.EXTRA_URL, "//evil.org/x")))
    }

    @Test
    fun appLinkOpensInTheWebView() {
        assertEquals("$origin/thread/9", loaded(Intent(Intent.ACTION_VIEW, Uri.parse("$origin/thread/9"))))
    }

    @Test
    fun mailtoOpensCompose() {
        assertEquals(
            "$origin/inbox?mailto=mailto%3Aa%40b.ch%3Fsubject%3DHi",
            loaded(Intent(Intent.ACTION_SENDTO, Uri.parse("mailto:a@b.ch?subject=Hi"))),
        )
    }
}
