package io.github.micheljung.tagmail.push

import io.github.micheljung.tagmail.Method
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import java.io.IOException
import java.util.concurrent.TimeUnit

/** AC13 branches with a fake server and a fake clock. */
@RunWith(RobolectricTestRunner::class)
class LivenessTest {
    private val server = FakeServer()
    private val store = MemoryPushStore().apply {
        enabled = true
        subscriptionId = 5
    }
    private val alerts = FakeAlerts()
    private val connector = FakeConnector()
    private var now = TimeUnit.DAYS.toMillis(100)
    private val liveness = Liveness(server.api(), store, Registration(server.api(), store, connector, alerts), alerts) { now }

    private fun list(vararg rows: Pair<Long, Boolean>) =
        json(200, rows.joinToString(",", "[", "]") { (id, current) -> """{"id":$id,"current":$current,"userAgent":"TagmailAndroid/1"}""" })

    init {
        server.on(Method.GET, "/api/push/key", json(200, """{"publicKey":"BKey"}"""))
    }

    @Test
    fun ownCurrentRowIsAlive() {
        server.on(Method.GET, "/api/push/subscriptions", list(3L to false, 5L to true))
        assertEquals(Liveness.Outcome.ALIVE, liveness.check(Liveness.Trigger.START))
        assertTrue(connector.events.isEmpty())
        assertEquals(listOf("GET /api/push/subscriptions"), server.calls.map { "${it.method} ${it.path}" })
    }

    @Test
    fun ownIdMissingReRegisters() {
        server.on(Method.GET, "/api/push/subscriptions", list(3L to true))
        assertEquals(Liveness.Outcome.REREGISTERED, liveness.check(Liveness.Trigger.DAILY))
        assertEquals(listOf("register:BKey"), connector.events)
    }

    @Test
    fun ownRowNotCurrentReRegisters() {
        server.on(Method.GET, "/api/push/subscriptions", list(5L to false))
        assertEquals(Liveness.Outcome.REREGISTERED, liveness.check(Liveness.Trigger.DAILY))
        assertEquals(listOf("register:BKey"), connector.events)
    }

    @Test
    fun noStoredIdReRegisters() {
        store.subscriptionId = null
        server.on(Method.GET, "/api/push/subscriptions", list(3L to true))
        assertEquals(Liveness.Outcome.REREGISTERED, liveness.check(Liveness.Trigger.SIGNED_IN))
    }

    @Test
    fun unauthorizedPromptsSignInOnceADay() {
        server.on(Method.GET, "/api/push/subscriptions", json(401, ""))
        assertEquals(Liveness.Outcome.SIGNED_OUT, liveness.check(Liveness.Trigger.DAILY))
        now += TimeUnit.HOURS.toMillis(2)
        assertEquals(Liveness.Outcome.SIGNED_OUT, liveness.check(Liveness.Trigger.START))
        assertEquals(listOf("signIn"), alerts.events)
        now += TimeUnit.DAYS.toMillis(1)
        liveness.check(Liveness.Trigger.DAILY)
        assertEquals(listOf("signIn", "signIn"), alerts.events)
        assertTrue(connector.events.isEmpty())
        assertEquals("liveness:401", store.lastError)
    }

    @Test
    fun ssoGateRedirectPromptsSignIn() {
        server.on(Method.GET, "/api/push/subscriptions", json(302, ""))
        assertEquals(Liveness.Outcome.SIGNED_OUT, liveness.check(Liveness.Trigger.DAILY))
        assertEquals(listOf("signIn"), alerts.events)
        assertEquals("liveness:gate:302", store.lastError)
        assertTrue(connector.events.isEmpty())
    }

    @Test
    fun forbiddenIsAFailureWithTheCodeNotSignIn() {
        server.on(Method.GET, "/api/push/subscriptions", json(403, """{"error":"session_only"}"""))
        assertEquals(Liveness.Outcome.FORBIDDEN, liveness.check(Liveness.Trigger.DAILY))
        assertEquals(listOf("failure:Notification check failed (session_only)"), alerts.events)
    }

    @Test
    fun networkErrorIsRecordedQuietly() {
        server.fail(Method.GET, "/api/push/subscriptions") { IOException("offline") }
        assertEquals(Liveness.Outcome.FAILED, liveness.check(Liveness.Trigger.DAILY))
        assertEquals(emptyList<String>(), alerts.events)
        assertEquals("liveness:io:IOException", store.lastError)
    }

    @Test
    fun successResetsThePromptLimit() {
        server.on(Method.GET, "/api/push/subscriptions", json(401, ""), list(5L to true), json(401, ""))
        liveness.check(Liveness.Trigger.DAILY)
        liveness.check(Liveness.Trigger.SIGNED_IN)
        liveness.check(Liveness.Trigger.SIGNED_IN)
        assertEquals(listOf("signIn", "signIn"), alerts.events)
    }

    @Test
    fun resumeIsThrottledOtherTriggersAreNot() {
        server.on(Method.GET, "/api/push/subscriptions", list(5L to true))
        assertEquals(Liveness.Outcome.ALIVE, liveness.check(Liveness.Trigger.RESUME))
        now += 10_000
        assertEquals(Liveness.Outcome.THROTTLED, liveness.check(Liveness.Trigger.RESUME))
        assertEquals(Liveness.Outcome.ALIVE, liveness.check(Liveness.Trigger.SIGNED_IN))
        now += Liveness.RESUME_THROTTLE_MS
        assertEquals(Liveness.Outcome.ALIVE, liveness.check(Liveness.Trigger.RESUME))
    }

    @Test
    fun disabledDoesNothing() {
        store.enabled = false
        assertEquals(Liveness.Outcome.DISABLED, liveness.check(Liveness.Trigger.START))
        assertTrue(server.calls.isEmpty())
    }

    @Test
    fun usesOnlyTheUngatedListRoute() {
        server.on(Method.GET, "/api/push/subscriptions", list(5L to true))
        liveness.check(Liveness.Trigger.START)
        assertTrue(server.calls.none { it.path.startsWith("/api/auth") })
    }
}
