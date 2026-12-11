package io.github.micheljung.tagmail.spike

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.edit
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.WebSettingsCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.ApiResult
import io.github.micheljung.tagmail.BuildConfig
import io.github.micheljung.tagmail.CookieCredentials
import io.github.micheljung.tagmail.Method
import io.github.micheljung.tagmail.describe
import org.unifiedpush.android.connector.UnifiedPush
import java.util.concurrent.Executors

class MainActivity : ComponentActivity() {
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private lateinit var status: TextView
    private lateinit var webView: WebView
    private val origin = Uri.parse(BuildConfig.ORIGIN)

    private val notificationPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            Probe.log(this, "POST_NOTIFICATIONS granted=$granted")
            if (!granted) show("Notifications denied: no spike notification can ever appear. Allow them in Settings.")
        }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Probe.activityCreated = true
        Probe.log(this, "activity create ${Probe.markers()}")

        status = TextView(this).apply { setPadding(16, 8, 16, 8) }
        val buttons = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            addView(button("Cookie probe") { cookieProbe() })
            addView(button("Register") { register() })
            addView(button("Test push") { testPush() })
            addView(button("Log") { startActivity(Intent(this@MainActivity, LogActivity::class.java)) })
            addView(button("Exit and kill") { exitAndKill() })
        }

        webView = WebView(this)
        Probe.webViewCreated = true
        Probe.log(this, "webview created ${Probe.markers()}")
        configureWebView()

        actionBar?.hide()
        setContentView(
            LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                // Edge-to-edge is forced on Android 15+: keep the buttons out from under the status bar.
                ViewCompat.setOnApplyWindowInsetsListener(this) { v, insets ->
                    val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime())
                    v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
                    WindowInsetsCompat.CONSUMED
                }
                addView(HorizontalScrollView(this@MainActivity).apply { addView(buttons) })
                addView(status, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
                addView(webView, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
            },
        )

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (webView.canGoBack()) webView.goBack() else finish()
                }
            },
        )

        requestNotificationPermission()
        if (savedInstanceState == null) webView.loadUrl(BuildConfig.ORIGIN + "/")
    }

    // The allow-list API is deprecated in androidx.webkit 1.18 (the header's origin
    // trial ended; current WebViews no longer send it). Kept, guarded, as in the shell.
    @Suppress("DEPRECATION")
    @SuppressLint("SetJavaScriptEnabled")
    private fun configureWebView() {
        val pkg = WebViewCompat.getCurrentWebViewPackage(this)
        val requestedWith = WebViewFeature.isFeatureSupported(WebViewFeature.REQUESTED_WITH_HEADER_ALLOW_LIST)
        // Same configuration as the shipping shell: empty allow-list where supported.
        if (requestedWith) WebSettingsCompat.setRequestedWithHeaderOriginAllowList(webView.settings, emptySet())
        Probe.log(
            this,
            "webview package=${pkg?.packageName} version=${pkg?.versionName} " +
                "REQUESTED_WITH_HEADER_ALLOW_LIST supported=$requestedWith emptied=$requestedWith",
        )
        webView.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mixedContentMode = android.webkit.WebSettings.MIXED_CONTENT_NEVER_ALLOW
            userAgentString = "$userAgentString TagmailSpike/${BuildConfig.VERSION_NAME}"
        }
        CookieManager.getInstance().setAcceptCookie(true)
        webView.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val url = request.url
                if (url.scheme == origin.scheme && url.host == origin.host && url.port == origin.port) return false
                // The login redirects to a sibling host (auth.<domain>); keep it inside the WebView
                // so the session cookie lands in this app, not in an external browser.
                val baseDomain = origin.host?.substringAfter('.', "")
                if (url.scheme == "https" && !baseDomain.isNullOrEmpty() && url.host?.endsWith(".$baseDomain") == true) return false
                if (url.scheme == "http" || url.scheme == "https") {
                    runCatching { startActivity(Intent(Intent.ACTION_VIEW, url)) }
                }
                return true
            }

            override fun onPageFinished(view: WebView, url: String?) = logUrl("onPageFinished", url)

            override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) =
                logUrl("doUpdateVisitedHistory", url)
        }
    }

    /** Logs only the path (no query: it can carry search terms) and remembers `/thread/{id}`. */
    private fun logUrl(via: String, url: String?) {
        val parsed = url?.let(Uri::parse)
        val path = parsed?.path ?: ""
        val sameOrigin = parsed?.host == origin.host
        Probe.log(this, "url via=$via sameOrigin=$sameOrigin path=${if (sameOrigin) path else "(other)"} webViewUrlMatches=${webView.url == url}")
        THREAD.matchEntire(path)?.let { m ->
            if (!sameOrigin) return
            getSharedPreferences(Probe.PREFS, Context.MODE_PRIVATE).edit {
                putLong(SpikePushService.KEY_THREAD_ID, m.groupValues[1].toLong())
            }
            Probe.log(this, "remembered threadId=${m.groupValues[1]}")
        }
    }

    override fun onPause() {
        super.onPause()
        CookieManager.getInstance().flush()
        Probe.log(this, "onPause cookieFlushed=true")
    }

    private fun requestNotificationPermission() {
        if (Build.VERSION.SDK_INT < 33) return
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) {
            Probe.log(this, "POST_NOTIFICATIONS already granted")
            return
        }
        notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun api() = Api(BuildConfig.ORIGIN, Probe.userAgent(), CookieCredentials(BuildConfig.ORIGIN))

    private fun cookieProbe() {
        val credentials = CookieCredentials(BuildConfig.ORIGIN)
        val cookie = credentials.cookieHeader()
        Probe.log(
            this,
            "cookie probe tagmail_session present=${cookie != null}, ${cookie?.length ?: 0} chars " +
                "cookieReadMs=${credentials.lastReadMs} mainThread=${credentials.lastReadOnMainThread} ${Probe.markers()}",
        )
        CookieManager.getInstance().flush()
        Probe.log(this, "cookie probe cookieFlushed=true")
        io.execute {
            val result = Api(BuildConfig.ORIGIN, Probe.userAgent(), credentials).request(Method.GET, "/api/auth/session")
            Probe.log(this, "native GET /api/auth/session status=${result.describe()}")
            show("Cookie present=${cookie != null}; session status ${result.describe()}")
        }
    }

    private fun register() {
        val distributors = UnifiedPush.getDistributors(this)
        Probe.log(this, "distributors count=${distributors.size} ntfy=${distributors.any { it.startsWith("io.heckel.ntfy") }}")
        io.execute {
            val key = api().request(Method.GET, "/api/push/key")
            val vapid = (key as? ApiResult.Ok)?.json()?.optString("publicKey")?.takeIf { it.isNotEmpty() }
            Probe.log(this, "native GET /api/push/key status=${key.describe()} vapidLen=${vapid?.length ?: 0}")
            if (vapid == null) {
                show("No VAPID key (${key.describe()}). Signed in?")
                return@execute
            }
            main.post {
                UnifiedPush.tryUseCurrentOrDefaultDistributor(this) { ok ->
                    Probe.log(this, "distributor selected=$ok saved=${UnifiedPush.getAckDistributor(this) ?: UnifiedPush.getSavedDistributor(this)}")
                    if (!ok) {
                        show("No distributor: install ntfy and try again.")
                        return@tryUseCurrentOrDefaultDistributor
                    }
                    try {
                        UnifiedPush.register(this, messageForDistributor = "Tagmail spike", vapid = vapid)
                        Probe.log(this, "register sent")
                        show("Register sent; watch the log for onNewEndpoint.")
                    } catch (e: RuntimeException) {
                        Probe.log(this, "register failed ${e.javaClass.simpleName}")
                        show("Register failed: ${e.javaClass.simpleName}")
                    }
                }
            }
        }
    }

    private fun testPush() {
        val id = getSharedPreferences(Probe.PREFS, Context.MODE_PRIVATE).getLong(SpikePushService.KEY_SUBSCRIPTION_ID, -1L)
        if (id <= 0) {
            show("No subscription id yet: tap Register first.")
            return
        }
        io.execute {
            val result = api().request(Method.POST, "/api/push/subscriptions/$id/test")
            Probe.log(this, "native POST test push id=$id status=${result.describe()}")
            show("Test push: ${result.describe()}")
        }
    }

    private fun exitAndKill() {
        CookieManager.getInstance().flush()
        Probe.log(this, "exit and kill cookieFlushed=true ${Probe.markers()}")
        finishAndRemoveTask()
        Process.killProcess(Process.myPid())
    }

    private fun show(text: String) = main.post { status.text = text }

    private fun button(label: String, onClick: () -> Unit) =
        Button(this).apply {
            text = label
            isAllCaps = false
            setOnClickListener { onClick() }
        }

    override fun onDestroy() {
        io.shutdown()
        super.onDestroy()
    }

    private companion object {
        val THREAD = Regex("^/thread/(\\d+)/?$")
    }
}
