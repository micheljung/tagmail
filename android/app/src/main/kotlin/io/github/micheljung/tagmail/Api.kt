package io.github.micheljung.tagmail

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.webkit.CookieManager
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URISyntaxException
import java.net.URL
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** HTTP methods the app uses. No PATCH: `HttpURLConnection` rejects it and nothing needs it. */
enum class Method { GET, POST, DELETE }

/** Outcome of one native API call. Only 401 means "sign in again". */
sealed interface ApiResult {
    /** 2xx; [body] is the raw response text (may be empty). */
    data class Ok(val status: Int, val body: String) : ApiResult {
        fun json(): JSONObject? = parseObject(body)
    }

    /** 401: the session is gone or expired. */
    data object SignedOut : ApiResult

    /**
     * 3xx: redirected, typically to an SSO gate in front of `/api` (oauth2-proxy) whose
     * session ran out. Never followed; the user has to open the app and sign in.
     */
    data class Gate(val status: Int) : ApiResult

    /** 403 with the server's error code (`csrf`, `session_only`, ...): a bug, never a sign-in prompt. */
    data class Forbidden(val code: String) : ApiResult

    /** Any other status ([status] set) or a transport error ([io] = exception class name). */
    data class Failed(val status: Int? = null, val io: String? = null) : ApiResult
}

/** Short, log-safe description: a status or error code, never a header or body. */
fun ApiResult.describe(): String = when (this) {
    is ApiResult.Ok -> status.toString()
    ApiResult.SignedOut -> "401"
    is ApiResult.Gate -> "gate:$status"
    is ApiResult.Forbidden -> "403:$code"
    is ApiResult.Failed -> status?.toString() ?: "io:$io"
}

/** Where native code gets its credential: the one place that reads it. */
fun interface CredentialSource {
    /** `Cookie` header value (`tagmail_session=...`), or null when signed out. */
    fun cookieHeader(): String?
}

/**
 * The only credential: the WebView's `tagmail_session` cookie, read from
 * [CookieManager] at call time. The value never leaves this request path.
 */
class CookieCredentials(private val origin: String) : CredentialSource {
    /** Milliseconds the last read took (diagnostics only). */
    @Volatile
    var lastReadMs: Long = 0
        private set

    /** Whether the last read ran on the main thread (directly or posted there). */
    @Volatile
    var lastReadOnMainThread: Boolean = false
        private set

    override fun cookieHeader(): String? {
        val start = SystemClock.elapsedRealtime()
        val all = try {
            lastReadOnMainThread = Looper.myLooper() == Looper.getMainLooper()
            CookieManager.getInstance().getCookie(origin)
        } catch (e: RuntimeException) {
            // Some WebView versions insist on the main thread for the first use.
            lastReadOnMainThread = true
            readOnMainThread()
        }
        lastReadMs = SystemClock.elapsedRealtime() - start
        return all?.split(';')
            ?.map { it.trim() }
            ?.firstOrNull { it.startsWith("$COOKIE_NAME=") && it.length > COOKIE_NAME.length + 1 }
    }

    private fun readOnMainThread(): String? {
        var result: String? = null
        val done = CountDownLatch(1)
        Handler(Looper.getMainLooper()).post {
            try {
                result = CookieManager.getInstance().getCookie(origin)
            } catch (_: RuntimeException) {
                // Leave null: treated as signed out.
            } finally {
                done.countDown()
            }
        }
        done.await(MAIN_THREAD_WAIT_MS, TimeUnit.MILLISECONDS)
        return result
    }

    companion object {
        const val COOKIE_NAME = "tagmail_session"
        private const val MAIN_THREAD_WAIT_MS = 2_000L
    }
}

/** Raw HTTP exchange, replaceable in tests. */
fun interface Transport {
    @Throws(IOException::class)
    fun execute(url: URL, method: Method, headers: Map<String, String>, body: ByteArray?): RawResponse
}

data class RawResponse(val status: Int, val body: String)

/** [Transport] over `HttpURLConnection`: never follows redirects (see [ApiResult.Gate]), fixed timeouts. */
object HttpTransport : Transport {
    override fun execute(url: URL, method: Method, headers: Map<String, String>, body: ByteArray?): RawResponse {
        val conn = url.openConnection() as HttpURLConnection
        try {
            conn.requestMethod = method.name
            conn.instanceFollowRedirects = false
            conn.connectTimeout = Api.TIMEOUT_MS
            conn.readTimeout = Api.TIMEOUT_MS
            conn.useCaches = false
            headers.forEach { (k, v) -> conn.setRequestProperty(k, v) }
            if (body != null) {
                conn.doOutput = true
                conn.setFixedLengthStreamingMode(body.size)
                conn.outputStream.use { it.write(body) }
            }
            val status = conn.responseCode
            val stream = if (status >= 400) conn.errorStream else conn.inputStream
            val text = stream?.use { it.readBytes().toString(Charsets.UTF_8) } ?: ""
            return RawResponse(status, text)
        } finally {
            conn.disconnect()
        }
    }
}

/**
 * Native client of the configured origin. Only https, only that origin;
 * sends the session cookie and `X-Requested-With: tagmail` (the server's
 * CSRF check). Never logs headers or bodies.
 */
class Api(
    origin: String,
    private val userAgent: String,
    private val credentials: CredentialSource,
    private val transport: Transport = HttpTransport,
) {
    private val origin: URI = checkOrigin(origin)

    fun request(method: Method, path: String, body: JSONObject? = null): ApiResult {
        val url = resolve(path)
        val headers = buildMap {
            put("X-Requested-With", "tagmail")
            put("User-Agent", userAgent)
            put("Accept", "application/json")
            if (body != null) put("Content-Type", "application/json")
            credentials.cookieHeader()?.let { put("Cookie", it) }
        }
        val response = try {
            transport.execute(url, method, headers, body?.toString()?.toByteArray(Charsets.UTF_8))
        } catch (e: IOException) {
            return ApiResult.Failed(io = e.javaClass.simpleName)
        }
        return map(response)
    }

    /** Absolute URL for [path] on the origin; throws for anything that could leave it. */
    fun resolve(path: String): URL {
        require(path.startsWith("/") && !path.startsWith("//")) { "path must be origin-relative" }
        require(path.none { it == '\\' || it == '@' || it.isWhitespace() || it.isISOControl() }) {
            "path has forbidden characters"
        }
        val uri = URI(origin.scheme, null, origin.host, origin.port, null, null, null).toString() + path
        val resolved = URI(uri)
        require(
            resolved.scheme == "https" && resolved.host == origin.host &&
                resolved.port == origin.port && resolved.rawUserInfo == null,
        ) { "path leaves the origin" }
        return resolved.toURL()
    }

    companion object {
        const val TIMEOUT_MS = 8_000

        /** `{product}/{version} (Android {release})`. */
        fun userAgent(product: String, versionName: String, androidRelease: String): String =
            "$product/$versionName (Android $androidRelease)"

        fun checkOrigin(origin: String): URI {
            val uri = try {
                URI(origin)
            } catch (e: URISyntaxException) {
                throw IllegalArgumentException("origin is not a URI", e)
            }
            require(uri.scheme == "https") { "origin must be https" }
            require(!uri.host.isNullOrEmpty() && uri.rawUserInfo == null) { "origin needs a host" }
            require((uri.rawPath ?: "").let { it.isEmpty() || it == "/" }) { "origin has no path" }
            require(uri.rawQuery == null && uri.rawFragment == null) { "origin has no query" }
            return uri
        }

        fun map(response: RawResponse): ApiResult = when (response.status) {
            in 200..299 -> ApiResult.Ok(response.status, response.body)
            in 300..399 -> ApiResult.Gate(response.status)
            401 -> ApiResult.SignedOut
            403 -> ApiResult.Forbidden(
                parseObject(response.body)?.optString("error")?.takeIf { it.isNotEmpty() } ?: "forbidden",
            )
            else -> ApiResult.Failed(status = response.status)
        }
    }
}

private fun parseObject(text: String): JSONObject? = try {
    if (text.isBlank()) null else JSONObject(text)
} catch (_: JSONException) {
    null
}
