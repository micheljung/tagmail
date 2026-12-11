package io.github.micheljung.tagmail

import java.net.URI
import java.net.URISyntaxException
import java.net.URLEncoder

/** Where a URL may go. Only [InApp] loads in the WebView. */
enum class Link {
    /** Same scheme, host and port as the origin: stays in the WebView. */
    InApp,

    /** Any other http(s) URL: opens in the browser. */
    External,

    /** `mailto:`: opens compose in the app. */
    Mailto,

    /** `tagmail-app://notifications`, a link from the web UI: opens the native notification settings. */
    Settings,

    /** Anything else (`intent:`, `javascript:`, `file:`, unparsable): dropped. */
    Blocked,
}

/** Pure URL routing for the shell (no Android types, unit-tested). */
object Links {
    fun classify(url: String, origin: String): Link {
        val uri = parse(url) ?: return Link.Blocked
        val base = parse(origin) ?: return Link.Blocked
        return when (uri.scheme?.lowercase()) {
            "mailto" -> Link.Mailto
            "tagmail-app" -> if (uri.host.equals("notifications", ignoreCase = true)) Link.Settings else Link.Blocked
            "https", "http" -> if (sameOrigin(uri, base)) Link.InApp else if (uri.host.isNullOrEmpty()) Link.Blocked else Link.External
            else -> Link.Blocked
        }
    }

    /**
     * Routing of a navigation the WebView is about to start. A main-frame **redirect** is the
     * WebView's own navigation (for example the SSO gate in front of the origin sending the
     * login to `auth.<domain>` and back): an https one stays in the WebView ([Link.InApp]), so
     * the session lands in this app. Only links the user opens to other hosts go to the browser.
     */
    fun navigation(url: String, origin: String, mainFrameRedirect: Boolean): Link {
        val link = classify(url, origin)
        val https = parse(url)?.scheme.equals("https", ignoreCase = true)
        return if (link == Link.External && mainFrameRedirect && https) Link.InApp else link
    }

    /** `origin + path` for a notification's `url` extra, or null unless it is an in-app path. */
    fun inAppUrl(origin: String, path: String?): String? {
        if (path == null || !path.startsWith("/") || path.startsWith("//") || path.contains('\\')) return null
        val url = origin.trimEnd('/') + path
        return url.takeIf { classify(it, origin) == Link.InApp }
    }

    /** Compose for a `mailto:` URI: `{origin}/inbox?mailto=<URL-encoded URI>`. */
    fun mailtoUrl(origin: String, mailto: String): String =
        origin.trimEnd('/') + "/inbox?mailto=" + URLEncoder.encode(mailto, Charsets.UTF_8.name()).replace("+", "%20")

    /** Path of an in-app URL (null for any other URL). */
    fun inAppPath(url: String?, origin: String): String? =
        url?.takeIf { classify(it, origin) == Link.InApp }?.let { parse(it)?.rawPath?.ifEmpty { "/" } }

    private fun sameOrigin(uri: URI, origin: URI): Boolean =
        uri.scheme.equals(origin.scheme, ignoreCase = true) &&
            uri.rawUserInfo == null &&
            uri.host != null && uri.host.equals(origin.host, ignoreCase = true) &&
            port(uri) == port(origin)

    private fun port(uri: URI): Int = when {
        uri.port != -1 -> uri.port
        uri.scheme.equals("https", ignoreCase = true) -> 443
        uri.scheme.equals("http", ignoreCase = true) -> 80
        else -> -1
    }

    private fun parse(url: String): URI? = try {
        URI(url.trim())
    } catch (_: URISyntaxException) {
        null
    }
}
