package io.github.micheljung.tagmail.push

import io.github.micheljung.tagmail.ApiResult
import io.github.micheljung.tagmail.Method
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** AC6, AC12, AC13 with a fake server, a fake connector and a fake clock. */
@RunWith(RobolectricTestRunner::class)
class RegistrationTest {
    private val endpoint = "https://ntfy.sh/upAbC123?up=1"
    private val vapid = "BPublicVapidKey"
    private val server = FakeServer()
    private val store = MemoryPushStore()
    private val alerts = FakeAlerts()
    private val connector = FakeConnector()
    private val registration = Registration(server.api(), store, connector, alerts)
    private var now = 1_000_000L
    private val liveness = Liveness(server.api(), store, registration, alerts) { now }

    /** The distributor redelivers the (same) endpoint with its keys on every register(). */
    private fun distributorRedelivers(url: String = endpoint) {
        connector.onRegister = { registration.onNewEndpoint(url, "p256dhKey", "authKey") }
    }

    private fun lastSubscribeBody() = JSONObject(server.calls(Method.POST, "/api/push/subscriptions").last().body!!)

    private fun row(id: Long, current: Boolean, ua: String = "TagmailAndroid/1.0 (Android 16)") =
        """{"id":$id,"endpointHost":"ntfy.sh","preview":false,"accountIds":null,"userAgent":"$ua","createdAt":1,"lastSuccessAt":null,"current":$current,"reminders":false}"""

    @Test
    fun enableFetchesTheKeyRegistersAndPostsTheEndpoint() {
        server.on(Method.GET, "/api/push/key", json(200, """{"publicKey":"$vapid"}"""))
        server.on(Method.POST, "/api/push/subscriptions", json(201, row(7, true)))
        server.on(Method.GET, "/api/push/subscriptions", json(200, "[${row(7, true)}]"))
        distributorRedelivers()

        assertTrue(registration.enable(preview = false) is ApiResult.Ok)

        assertEquals(listOf("register:$vapid"), connector.events)
        val body = lastSubscribeBody()
        assertEquals(endpoint, body.getString("endpoint"))
        assertEquals("p256dhKey", body.getJSONObject("keys").getString("p256dh"))
        assertEquals("authKey", body.getJSONObject("keys").getString("auth"))
        assertEquals(false, body.getBoolean("preview"))
        assertFalse(body.has("oldEndpoint"))
        assertEquals(7L, store.subscriptionId)
        assertEquals(endpoint, store.endpoint)
        assertTrue(store.enabled)
        assertEquals(emptyList<String>(), alerts.events)
    }

    @Test
    fun enableWhileSignedOutOrGatedDoesNotRegister() {
        server.on(Method.GET, "/api/push/key", json(302, ""))
        assertEquals(ApiResult.Gate(302), registration.enable(preview = true))
        server.on(Method.GET, "/api/push/key", json(401, ""))
        assertEquals(ApiResult.SignedOut, registration.enable(preview = true))
        assertEquals(emptyList<String>(), connector.events)
        assertEquals("key:401", store.lastError)
        assertTrue("enabled stays on so liveness finishes it after sign-in", store.enabled)
    }

    @Test
    fun endpointRotationSendsOldEndpoint() {
        store.enabled = true
        store.endpoint = endpoint
        store.subscriptionId = 7
        server.on(Method.POST, "/api/push/subscriptions", json(201, row(8, true)))
        server.on(Method.GET, "/api/push/subscriptions", json(200, "[${row(8, true)}]"))

        registration.onNewEndpoint("https://ntfy.sh/upNew?up=1", "k", "a")

        val body = lastSubscribeBody()
        assertEquals("https://ntfy.sh/upNew?up=1", body.getString("endpoint"))
        assertEquals(endpoint, body.getString("oldEndpoint"))
        assertEquals(8L, store.subscriptionId)
        assertEquals("https://ntfy.sh/upNew?up=1", store.endpoint)
    }

    @Test
    fun endpointWhileDisabledIsIgnored() {
        assertNull(registration.onNewEndpoint(endpoint, "k", "a"))
        assertTrue(server.calls.isEmpty())
    }

    @Test
    fun failedPostKeepsTheOldEndpointForTheNextTry() {
        store.enabled = true
        store.endpoint = endpoint
        server.on(Method.POST, "/api/push/subscriptions", json(401, ""))
        registration.onNewEndpoint("https://ntfy.sh/upNew?up=1", "k", "a")
        assertEquals(endpoint, store.endpoint)
        assertEquals(listOf("signIn"), alerts.events)
        assertEquals("subscribe:401", store.lastError)
    }

    /**
     * AC6 + AC13, the pre-mortem's "notifications stopped" path: 401, then sign-in in the
     * WebView, then the row is gone, register() again, the redelivered endpoint is posted
     * with the stored preview, and the new id from the 201 is kept.
     */
    @Test
    fun signedOutThenLoginThenReRegisterStoresTheNewId() {
        store.enabled = true
        store.preview = false
        store.subscriptionId = 5
        store.endpoint = endpoint
        distributorRedelivers()

        server.on(Method.GET, "/api/push/subscriptions", json(401, """{"error":"unauthorized"}"""))
        assertEquals(Liveness.Outcome.SIGNED_OUT, liveness.check(Liveness.Trigger.DAILY))
        assertEquals(listOf("signIn"), alerts.events)
        assertTrue(connector.events.isEmpty())

        // Signed in again: the cascade deleted row 5.
        server.on(Method.GET, "/api/push/subscriptions", json(200, "[]"), json(200, "[${row(9, true)}]"))
        server.on(Method.GET, "/api/push/key", json(200, """{"publicKey":"$vapid"}"""))
        server.on(Method.POST, "/api/push/subscriptions", json(201, row(9, true)))
        now += 1_000
        assertEquals(Liveness.Outcome.REREGISTERED, liveness.check(Liveness.Trigger.SIGNED_IN))

        assertEquals(listOf("register:$vapid"), connector.events)
        val body = lastSubscribeBody()
        assertEquals(endpoint, body.getString("endpoint"))
        assertEquals("p256dhKey", body.getJSONObject("keys").getString("p256dh"))
        assertEquals(false, body.getBoolean("preview"))
        assertFalse("same endpoint, nothing rotated", body.has("oldEndpoint"))
        assertEquals(9L, store.subscriptionId)
        assertEquals(listOf("signIn"), alerts.events)
    }

    /** Same path, but the old row is still there (cascade not yet run): 200 with the same id. */
    @Test
    fun reRegisterAnsweredWith200KeepsTheSameId() {
        store.enabled = true
        store.subscriptionId = 5
        store.endpoint = endpoint
        distributorRedelivers()
        server.on(Method.GET, "/api/push/subscriptions", json(200, "[${row(5, false)}]"), json(200, "[${row(5, true)}]"))
        server.on(Method.GET, "/api/push/key", json(200, """{"publicKey":"$vapid"}"""))
        server.on(Method.POST, "/api/push/subscriptions", json(200, row(5, true)))

        assertEquals(Liveness.Outcome.REREGISTERED, liveness.check(Liveness.Trigger.SIGNED_IN))

        assertEquals(5L, store.subscriptionId)
        assertEquals(true, lastSubscribeBody().getBoolean("preview"))
        assertEquals(Liveness.Outcome.ALIVE, liveness.check(Liveness.Trigger.SIGNED_IN))
    }

    @Test
    fun disableDeletesTheRowThenUnregisters() {
        store.enabled = true
        store.subscriptionId = 5
        store.endpoint = endpoint
        server.on(Method.DELETE, "/api/push/subscriptions/5", json(204, ""))
        var deletedFirst = false
        connector.onUnregister = { deletedFirst = server.calls(Method.DELETE, "/api/push/subscriptions/5").size == 1 }

        registration.disable()

        assertTrue(deletedFirst)
        assertEquals(listOf("unregister"), connector.events)
        assertFalse(store.enabled)
        assertNull(store.subscriptionId)
        assertNull(store.endpoint)
    }

    @Test
    fun distributorUnregisterDeletesTheRow() {
        store.enabled = true
        store.subscriptionId = 5
        server.on(Method.DELETE, "/api/push/subscriptions/5", json(204, ""))
        registration.onUnregistered()
        assertEquals(1, server.calls(Method.DELETE, "/api/push/subscriptions/5").size)
        assertFalse(store.enabled)
        assertNull(store.subscriptionId)
    }

    @Test
    fun anotherAndroidBrowserSubscriptionWarns() {
        store.enabled = true
        server.on(Method.POST, "/api/push/subscriptions", json(201, row(7, true)))
        server.on(
            Method.GET, "/api/push/subscriptions",
            json(200, "[${row(7, true)},${row(3, false, "Mozilla/5.0 (Linux; Android 16; Pixel 8) Chrome/140.0 Mobile Safari/537.36")}]"),
        )
        registration.onNewEndpoint(endpoint, "k", "a")
        assertEquals(listOf("duplicate"), alerts.events)
    }

    @Test
    fun duplicateRule() {
        val rows = { ua: String? -> listOf(Registration.Row(1, true, "TagmailAndroid/1.0 (Android 16)"), Registration.Row(2, false, ua)) }
        assertTrue(Registration.otherAndroidBrowser(rows("Mozilla/5.0 (Linux; Android 16) Firefox/140"), 1))
        assertTrue("PWA push inside the app's own WebView also doubles", Registration.otherAndroidBrowser(rows("Mozilla/5.0 (Linux; Android 16) wv TagmailAndroid/1.0"), 1))
        assertFalse(Registration.otherAndroidBrowser(rows("Mozilla/5.0 (X11; Linux x86_64) Firefox/140"), 1))
        assertFalse(Registration.otherAndroidBrowser(rows("TagmailAndroid/0.9 (Android 15)"), 1))
        assertFalse(Registration.otherAndroidBrowser(rows(null), 1))
        assertFalse(Registration.otherAndroidBrowser(null, 1))
    }
}
