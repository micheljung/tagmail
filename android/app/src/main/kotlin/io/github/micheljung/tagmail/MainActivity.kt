package io.github.micheljung.tagmail

import android.Manifest
import android.annotation.SuppressLint
import android.app.DownloadManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Message
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.URLUtil
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.view.ViewGroup
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.net.toUri
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.WebSettingsCompat
import androidx.webkit.WebViewFeature

/** System and predictive back walk the WebView history; at its root they leave the app. */
class WebBackCallback(
    private val history: History,
    private val finish: () -> Unit,
) : OnBackPressedCallback(true) {
    interface History {
        fun canGoBack(): Boolean
        fun goBack()
    }

    /** Call after every history change, so predictive back previews "leave app" at the root. */
    fun sync() {
        isEnabled = history.canGoBack()
    }

    override fun handleOnBackPressed() {
        if (history.canGoBack()) {
            history.goBack()
        } else {
            isEnabled = false
            finish()
        }
    }
}

/** Notices the WebView leaving the login route after it was there (a sign-in happened). */
class LoginRouteWatcher {
    private var onLogin = false

    /** Returns true exactly when [path] leaves the login route. */
    fun onPath(path: String?): Boolean {
        if (path == null) return false
        val login = path == LOGIN || path.startsWith("$LOGIN/")
        val left = onLogin && !login
        onLogin = login
        return left
    }

    private companion object {
        const val LOGIN = "/login"
    }
}

/** Hooks the push code attaches to (liveness, notification suppression). No-ops by default. */
interface ShellHooks {
    /** The activity was created fresh (app start). */
    fun started() {}
    fun resumed(currentPath: String?) {}
    fun paused() {}
    fun signedIn() {}
    fun pathChanged(path: String?) {}

    companion object {
        @Volatile
        var current: ShellHooks = object : ShellHooks {}
    }
}

class MainActivity : ComponentActivity() {
    private val origin = BuildConfig.ORIGIN
    private lateinit var webView: WebView
    private lateinit var back: WebBackCallback
    private val loginWatcher = LoginRouteWatcher()
    private var pendingChooser: ValueCallback<Array<Uri>>? = null
    private var lastInAppUrl: String? = null

    private val chooser = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        pendingChooser?.onReceiveValue(WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data))
        pendingChooser = null
    }

    private val storagePermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) Toast.makeText(this, R.string.download_retry, Toast.LENGTH_SHORT).show()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        webView = WebView(this)
        configure(webView)
        setContentView(webView)
        // Edge-to-edge is forced from Android 15: keep the page out from under the system bars,
        // the display cutout and the keyboard.
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(android.R.id.content)) { v, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or
                    WindowInsetsCompat.Type.ime(),
            )
            v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            WindowInsetsCompat.CONSUMED
        }

        back = WebBackCallback(
            object : WebBackCallback.History {
                override fun canGoBack() = webView.canGoBack()
                override fun goBack() = webView.goBack()
            },
            ::finish,
        )
        onBackPressedDispatcher.addCallback(this, back)

        if (savedInstanceState != null) {
            webView.restoreState(savedInstanceState)
        }
        if (savedInstanceState == null || webView.url == null) {
            webView.loadUrl(startUrl(intent) ?: "$origin/")
        }
        back.sync()
        if (savedInstanceState == null) ShellHooks.current.started()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        startUrl(intent)?.let(webView::loadUrl)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        webView.saveState(outState)
    }

    override fun onResume() {
        super.onResume()
        webView.onResume()
        ShellHooks.current.resumed(Links.inAppPath(webView.url, origin))
    }

    override fun onPause() {
        ShellHooks.current.paused()
        webView.onPause()
        CookieManager.getInstance().flush()
        super.onPause()
    }

    override fun onDestroy() {
        pendingChooser?.onReceiveValue(null)
        pendingChooser = null
        webView.destroy()
        super.onDestroy()
    }

    /** The URL an intent asks for: an origin link, a notification path or a `mailto:`. */
    private fun startUrl(intent: Intent?): String? {
        if (intent == null) return null
        intent.getStringExtra(EXTRA_URL)?.let { path -> return Links.inAppUrl(origin, path) }
        val data = intent.dataString ?: return null
        return when (intent.action) {
            Intent.ACTION_VIEW, Intent.ACTION_SENDTO -> when (Links.classify(data, origin)) {
                Link.InApp -> data
                Link.Mailto -> Links.mailtoUrl(origin, data)
                Link.External, Link.Settings, Link.Blocked -> null
            }
            else -> null
        }
    }

    // The X-Requested-With allow-list API is deprecated and restricted in androidx.webkit 1.18
    // ("the origin trial ... has ended, so this API no longer does anything"; current WebViews
    // no longer send the header). Kept, guarded, as the plan's AC14 hardening for old WebViews.
    @Suppress("DEPRECATION")
    @SuppressLint("SetJavaScriptEnabled", "RestrictedApi")
    private fun configure(view: WebView) {
        view.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            setSupportMultipleWindows(true)
            javaScriptCanOpenWindowsAutomatically = false
            userAgentString = "$userAgentString TagmailAndroid/${BuildConfig.VERSION_NAME}"
        }
        if (WebViewFeature.isFeatureSupported(WebViewFeature.REQUESTED_WITH_HEADER_ALLOW_LIST)) {
            WebSettingsCompat.setRequestedWithHeaderOriginAllowList(view.settings, emptySet())
        }
        CookieManager.getInstance().setAcceptCookie(true)
        view.webViewClient = ShellClient()
        view.webChromeClient = ShellChromeClient()
        view.setDownloadListener { url, userAgent, contentDisposition, mimeType, _ ->
            download(url, userAgent, contentDisposition, mimeType)
        }
    }

    /**
     * Routes a URL the WebView wants to open; true when the WebView must not load it.
     * [mainFrameRedirect]: the WebView's own navigation was redirected (SSO gate), see [Links.navigation].
     */
    private fun route(url: String, mainFrameRedirect: Boolean = false): Boolean = when (Links.navigation(url, origin, mainFrameRedirect)) {
        Link.InApp -> false
        Link.External -> {
            openExternally(url.toUri())
            true
        }
        Link.Mailto -> {
            webView.loadUrl(Links.mailtoUrl(origin, url))
            true
        }
        Link.Settings -> {
            startActivity(Intent(this, SettingsActivity::class.java))
            true
        }
        Link.Blocked -> true
    }

    private fun openExternally(uri: Uri) {
        val view = Intent(Intent.ACTION_VIEW, uri)
            .addCategory(Intent.CATEGORY_BROWSABLE)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            startActivity(view)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(this, R.string.no_browser, Toast.LENGTH_SHORT).show()
        }
    }

    private fun download(url: String, userAgent: String, contentDisposition: String?, mimeType: String?) {
        when (Links.classify(url, origin)) {
            Link.InApp -> Unit
            Link.External -> return openExternally(url.toUri())
            Link.Mailto, Link.Settings, Link.Blocked -> return
        }
        if (Build.VERSION.SDK_INT < 29 &&
            checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) != PackageManager.PERMISSION_GRANTED
        ) {
            storagePermission.launch(Manifest.permission.WRITE_EXTERNAL_STORAGE)
            return
        }
        val name = URLUtil.guessFileName(url, contentDisposition, mimeType)
        val request = DownloadManager.Request(url.toUri())
            .setMimeType(mimeType)
            .addRequestHeader("User-Agent", userAgent)
            .setTitle(name)
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
            .setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, name)
        // Same origin only (checked above): the session cookie never goes anywhere else.
        CookieManager.getInstance().getCookie(url)?.let { request.addRequestHeader("Cookie", it) }
        getSystemService(DownloadManager::class.java).enqueue(request)
        Toast.makeText(this, getString(R.string.downloading, name), Toast.LENGTH_SHORT).show()
    }

    /**
     * A crashed or reclaimed renderer leaves its WebView unusable (blank). Replace it in place
     * with a fresh one at the last in-app page; the dead one must not be touched again.
     */
    private fun replaceWebView(dead: WebView) {
        val parent = dead.parent as? ViewGroup
        parent?.removeView(dead)
        dead.destroy()
        webView = WebView(this)
        configure(webView)
        setContentView(webView)
        webView.loadUrl(lastInAppUrl ?: "$origin/")
        back.sync()
    }

    private inner class ShellClient : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
            route(request.url.toString(), request.isRedirect && request.isForMainFrame)

        override fun doUpdateVisitedHistory(view: WebView, url: String?, isReload: Boolean) {
            back.sync()
            val path = Links.inAppPath(url, origin)
            if (path != null) lastInAppUrl = url
            ShellHooks.current.pathChanged(path)
            if (loginWatcher.onPath(path)) ShellHooks.current.signedIn()
        }

        /** A crashed or reclaimed renderer must not take the app down or leave it blank. */
        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            if (view === webView) replaceWebView(view)
            return true
        }

        override fun onPageFinished(view: WebView, url: String?) {
            back.sync()
            if (loginWatcher.onPath(Links.inAppPath(url, origin))) ShellHooks.current.signedIn()
        }
    }

    private inner class ShellChromeClient : WebChromeClient() {
        override fun onShowFileChooser(
            view: WebView,
            callback: ValueCallback<Array<Uri>>,
            params: FileChooserParams,
        ): Boolean {
            pendingChooser?.onReceiveValue(null)
            pendingChooser = callback
            return try {
                chooser.launch(params.createIntent())
                true
            } catch (_: ActivityNotFoundException) {
                pendingChooser = null
                false
            }
        }

        /** `target=_blank` and `window.open`: catch the first URL in a throwaway WebView and route it. */
        override fun onCreateWindow(view: WebView, isDialog: Boolean, isUserGesture: Boolean, resultMsg: Message): Boolean {
            if (!isUserGesture) return false
            val popup = WebView(view.context)
            popup.webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(v: WebView, request: WebResourceRequest): Boolean {
                    val url = request.url.toString()
                    if (!route(url)) webView.loadUrl(url)
                    v.destroy()
                    return true
                }

                override fun onRenderProcessGone(v: WebView, detail: RenderProcessGoneDetail): Boolean {
                    v.destroy()
                    return true
                }
            }
            val transport = resultMsg.obj as WebView.WebViewTransport
            transport.webView = popup
            resultMsg.sendToTarget()
            return true
        }
    }

    companion object {
        /** Path (e.g. `/thread/42`) a notification asks to open; loaded only if in-app. */
        const val EXTRA_URL = "url"
    }
}
