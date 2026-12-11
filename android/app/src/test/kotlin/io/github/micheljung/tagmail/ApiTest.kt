package io.github.micheljung.tagmail

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import com.sun.net.httpserver.HttpServer
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.SocketTimeoutException
import java.net.URL

/** Robolectric only for the real `org.json`; no Android behaviour is exercised. */
@RunWith(RobolectricTestRunner::class)
class ApiTest {
    private class Recorder(private val reply: (URL) -> RawResponse) : Transport {
        val calls = mutableListOf<Triple<URL, Method, Map<String, String>>>()
        var body: String? = null

        override fun execute(url: URL, method: Method, headers: Map<String, String>, body: ByteArray?): RawResponse {
            calls += Triple(url, method, headers)
            this.body = body?.toString(Charsets.UTF_8)
            return reply(url)
        }
    }

    private fun api(cookie: String? = "tagmail_session=abc", reply: (URL) -> RawResponse) =
        Recorder(reply).let { it to Api("https://mail.example.ch", "TagmailAndroid/1.0 (Android 16)", { cookie }, it) }

    @Test
    fun okCarriesStatusAndBody() {
        val (_, a) = api { RawResponse(201, """{"id":7}""") }
        val r = a.request(Method.POST, "/api/push/subscriptions", JSONObject().put("endpoint", "x"))
        assertTrue(r is ApiResult.Ok)
        r as ApiResult.Ok
        assertEquals(201, r.status)
        assertEquals(7L, r.json()!!.getLong("id"))
        val (_, b) = api { RawResponse(200, "") }
        assertEquals(ApiResult.Ok(200, ""), b.request(Method.GET, "/api/auth/session"))
        assertNull((b.request(Method.GET, "/x") as ApiResult.Ok).json())
    }

    @Test
    fun unauthorizedMeansSignedOut() {
        val (_, a) = api { RawResponse(401, """{"error":"unauthorized","message":"x"}""") }
        assertEquals(ApiResult.SignedOut, a.request(Method.GET, "/api/push/subscriptions"))
    }

    @Test
    fun forbiddenKeepsTheServerCode() {
        val (_, a) = api { RawResponse(403, """{"error":"csrf","message":"cross-site request"}""") }
        assertEquals(ApiResult.Forbidden("csrf"), a.request(Method.POST, "/api/ops"))
        val (_, b) = api { RawResponse(403, "<html>") }
        assertEquals(ApiResult.Forbidden("forbidden"), b.request(Method.POST, "/api/ops"))
    }

    @Test
    fun otherStatusesAndIoFail() {
        val (_, a) = api { RawResponse(500, "") }
        assertEquals(ApiResult.Failed(status = 500), a.request(Method.GET, "/api/ops/x"))
        val (_, b) = api { throw SocketTimeoutException("timeout") }
        assertEquals(ApiResult.Failed(io = "SocketTimeoutException"), b.request(Method.GET, "/api/ops/x"))
        val (_, c) = api { throw IOException("x") }
        assertEquals("io:IOException", c.request(Method.GET, "/x").describe())
    }

    @Test
    fun redirectsAreAGateNeverSuccess() {
        for (status in listOf(301, 302, 303, 307, 308)) {
            val (rec, a) = api { RawResponse(status, "") }
            val r = a.request(Method.GET, "/api/push/subscriptions")
            assertEquals(ApiResult.Gate(status), r)
            assertFalse(r is ApiResult.Ok)
            assertEquals(1, rec.calls.size)
        }
        assertEquals("gate:302", ApiResult.Gate(302).describe())
    }

    /** The real transport hands a 302 back instead of following it to the SSO host. */
    @Test
    fun httpTransportDoesNotFollowRedirects() {
        val server = HttpServer.create(InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0)
        var followed = false
        server.createContext("/api/push/subscriptions") { ex ->
            ex.responseHeaders.add("Location", "http://127.0.0.1:${server.address.port}/sso")
            ex.sendResponseHeaders(302, -1)
            ex.close()
        }
        server.createContext("/sso") { ex ->
            followed = true
            ex.sendResponseHeaders(200, -1)
            ex.close()
        }
        server.start()
        try {
            val url = URL("http://127.0.0.1:${server.address.port}/api/push/subscriptions")
            val raw = HttpTransport.execute(url, Method.GET, emptyMap(), null)
            assertEquals(302, raw.status)
            assertFalse(followed)
            assertEquals(ApiResult.Gate(302), Api.map(raw))
        } finally {
            server.stop(0)
        }
    }

    @Test
    fun sendsCookieCsrfHeaderAndUserAgent() {
        val (rec, a) = api { RawResponse(200, "{}") }
        a.request(Method.DELETE, "/api/push/subscriptions/3")
        val (url, method, headers) = rec.calls.single()
        assertEquals(URL("https://mail.example.ch/api/push/subscriptions/3"), url)
        assertEquals(Method.DELETE, method)
        assertEquals("tagmail", headers["X-Requested-With"])
        assertEquals("tagmail_session=abc", headers["Cookie"])
        assertEquals("TagmailAndroid/1.0 (Android 16)", headers["User-Agent"])
        assertFalse(headers.containsKey("Origin"))
    }

    @Test
    fun noCookieSendsNoCookieHeader() {
        val (rec, a) = api(cookie = null) { RawResponse(401, "") }
        assertEquals(ApiResult.SignedOut, a.request(Method.GET, "/api/auth/session"))
        assertFalse(rec.calls.single().third.containsKey("Cookie"))
    }

    @Test
    fun postsJsonBody() {
        val (rec, a) = api { RawResponse(202, "") }
        a.request(Method.POST, "/api/ops", JSONObject().put("kind", "markRead"))
        assertEquals("""{"kind":"markRead"}""", rec.body)
        assertEquals("application/json", rec.calls.single().third["Content-Type"])
    }

    @Test
    fun methodsAreOnlyGetPostDelete() {
        assertEquals(listOf("GET", "POST", "DELETE"), Method.entries.map { it.name })
    }

    @Test
    fun originMustBeBareHttps() {
        for (bad in listOf("http://mail.example.ch", "https://", "https://mail.example.ch/app", "https://u@mail.example.ch", "https://mail.example.ch?x=1", "file:///x")) {
            assertThrows(bad, IllegalArgumentException::class.java) { Api.checkOrigin(bad) }
        }
        Api.checkOrigin("https://mail.example.ch/")
        Api.checkOrigin("https://mail.example.ch:8443")
    }

    @Test
    fun pathsCannotLeaveTheOrigin() {
        val (rec, a) = api { RawResponse(200, "") }
        for (bad in listOf("//evil.org/x", "https://evil.org/x", "api/ops", "@evil.org", "/\\evil.org", "/a b", "")) {
            assertThrows(bad, IllegalArgumentException::class.java) { a.request(Method.GET, bad) }
        }
        assertTrue(rec.calls.isEmpty())
        assertEquals(URL("https://mail.example.ch:8443/api/ops?x=1"), Api("https://mail.example.ch:8443", "ua", { null }).resolve("/api/ops?x=1"))
    }
}
