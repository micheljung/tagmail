package io.github.micheljung.tagmail

import android.content.Intent
import android.net.Uri
import android.view.ViewGroup
import android.webkit.WebView
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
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

    private fun request(url: String, redirect: Boolean, mainFrame: Boolean = true) = object : WebResourceRequest {
        override fun getUrl(): Uri = Uri.parse(url)
        override fun isForMainFrame() = mainFrame
        override fun isRedirect() = redirect
        override fun hasGesture() = !redirect
        override fun getMethod() = "GET"
        override fun getRequestHeaders(): Map<String, String> = emptyMap()
    }

    private fun webView(activity: MainActivity) =
        activity.findViewById<ViewGroup>(android.R.id.content).getChildAt(0) as WebView

    @Test
    fun ssoRedirectStaysInTheWebViewClickedLinksGoToTheBrowser() {
        val activity = Robolectric.buildActivity(MainActivity::class.java, main()).setup().get()
        val web = webView(activity)
        val client = shadowOf(web).webViewClient
        val sso = "https://auth.example.ch/oauth2/start?rd=%2F"

        assertFalse(client.shouldOverrideUrlLoading(web, request(sso, redirect = true)))
        assertNull(shadowOf(activity).nextStartedActivity)

        assertTrue(client.shouldOverrideUrlLoading(web, request("https://auth.example.ch/help", redirect = false)))
        val opened = shadowOf(activity).nextStartedActivity
        assertEquals(Intent.ACTION_VIEW, opened.action)
        assertEquals("https://auth.example.ch/help", opened.dataString)

        // A redirect inside a frame is not the WebView's own navigation.
        assertTrue(client.shouldOverrideUrlLoading(web, request(sso, redirect = true, mainFrame = false)))
    }

    @Test
    fun crashedRendererIsReplacedAtTheLastPage() {
        val activity = Robolectric.buildActivity(MainActivity::class.java, main()).setup().get()
        val dead = webView(activity)
        val client = shadowOf(dead).webViewClient
        client.doUpdateVisitedHistory(dead, "$origin/thread/5", false)
        client.doUpdateVisitedHistory(dead, "https://auth.example.ch/x", false)

        assertTrue(client.onRenderProcessGone(dead, object : RenderProcessGoneDetail() {
            override fun didCrash() = true
            override fun rendererPriorityAtExit() = 0
        }))

        val fresh = webView(activity)
        assertNotSame(dead, fresh)
        assertEquals("$origin/thread/5", shadowOf(fresh).lastLoadedUrl)
        assertFalse(activity.isFinishing)
    }

    @Test
    fun shellHooksSeeStartResumePauseAndPaths() {
        val seen = mutableListOf<String>()
        val previous = ShellHooks.current
        ShellHooks.current = object : ShellHooks {
            override fun started() { seen += "started" }
            override fun resumed(currentPath: String?) { seen += "resumed" }
            override fun paused() { seen += "paused" }
            override fun pathChanged(path: String?) { seen += "path:$path" }
            override fun signedIn() { seen += "signedIn" }
        }
        try {
            val controller = Robolectric.buildActivity(MainActivity::class.java, main()).setup()
            val web = webView(controller.get())
            val client = shadowOf(web).webViewClient
            client.doUpdateVisitedHistory(web, "$origin/login", false)
            client.doUpdateVisitedHistory(web, "$origin/thread/9", false)
            controller.pause()
            assertEquals(listOf("started", "resumed", "path:/login", "path:/thread/9", "signedIn", "paused"), seen)
        } finally {
            ShellHooks.current = previous
        }
    }
}
