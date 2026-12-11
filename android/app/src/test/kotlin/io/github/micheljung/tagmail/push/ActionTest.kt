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
import java.io.File
import java.net.SocketTimeoutException
import java.util.UUID

/** AC9, AC10: wire bodies, the 5 s watch and every failure path. */
@RunWith(RobolectricTestRunner::class)
class ActionTest {
    private val opId = "0b6f1c1e-6a39-4c55-9a43-2b8f64a2a7f1"
    private var clock = 0L

    private fun run(server: FakeServer, kind: OpKind = OpKind.MARK_READ) =
        OpAction.run(server.api(), kind, 42, opId, now = { clock }, sleep = { clock += it })

    private fun accepted(vararg states: String) = FakeServer().apply {
        on(Method.POST, "/api/ops", json(202, """{"opId":"$opId","status":"pending"}"""))
        on(Method.GET, "/api/ops/$opId", *states.map { json(200, """{"opId":"$opId","status":"$it"}""") }.toTypedArray())
    }

    @Test
    fun markReadAndDeleteWireBodies() {
        for ((kind, wire) in listOf(OpKind.MARK_READ to "markRead", OpKind.TRASH to "trash")) {
            val server = accepted("done")
            run(server, kind)
            val post = server.calls(Method.POST, "/api/ops").single()
            val body = JSONObject(post.body!!)
            assertEquals(setOf("opId", "kind", "threadIds"), body.keys().asSequence().toSet())
            assertEquals(wire, body.getString("kind"))
            assertEquals(opId, body.getString("opId"))
            assertEquals("[42]", body.getJSONArray("threadIds").toString())
            assertEquals("tagmail", post.headers["X-Requested-With"])
            assertEquals("tagmail_session=secret", post.headers["Cookie"])
        }
    }

    @Test
    fun defaultOpIdIsAFreshUuid() {
        val ids = (1..2).map {
            val server = accepted("done")
            OpAction.run(server.api(), OpKind.TRASH, 1, now = { clock }, sleep = { clock += it })
            JSONObject(server.calls(Method.POST, "/api/ops").single().body!!).getString("opId")
        }
        ids.forEach { UUID.fromString(it) }
        assertTrue(ids[0] != ids[1])
    }

    @Test
    fun noActionEverSerialisesDelete() {
        assertEquals(listOf("markRead", "trash"), OpKind.entries.map { it.wire })
        for (kind in OpKind.entries) {
            val text = OpAction.body(kind, 1, opId).toString()
            assertFalse(text, text.contains("\"delete\""))
        }
    }

    /** The CI grep (AC9), also here so it fails locally first. */
    @Test
    fun noDeleteLiteralInKotlinSources() {
        val sources = File("src/main/kotlin")
        assertTrue(sources.absolutePath, sources.isDirectory)
        val hits = sources.walkTopDown().filter { it.isFile }.flatMap { f ->
            f.readLines().withIndex().filter { it.value.contains("\"delete\"") }.map { "${f.name}:${it.index + 1}" }
        }.toList()
        assertEquals(emptyList<String>(), hits)
    }

    @Test
    fun doneClosesTheNotification() {
        val server = accepted("pending", "done")
        val result = run(server)
        assertEquals("done", result.state)
        assertEquals(2, server.calls(Method.GET, "/api/ops/$opId").size)
        assertEquals(ActionOutcome.Done, ActionOutcome.of(result))
    }

    @Test
    fun stillPendingAfterFiveSecondsAlsoCloses() {
        val server = accepted("pending")
        val result = run(server)
        assertEquals("pending", result.state)
        assertEquals(10, server.calls(Method.GET, "/api/ops/$opId").size)
        assertEquals(5_000L, clock)
        assertEquals(ActionOutcome.Done, ActionOutcome.of(result))
    }

    @Test
    fun failedOpShowsAFailure() {
        val result = run(accepted("failed"))
        assertEquals(ActionOutcome.Failed(), ActionOutcome.of(result))
    }

    @Test
    fun unauthorizedAsksToSignIn() {
        val server = FakeServer().apply { on(Method.POST, "/api/ops", json(401, """{"error":"unauthorized"}""")) }
        val result = run(server)
        assertEquals(ApiResult.SignedOut, result.post)
        assertTrue(server.calls(Method.GET, "/api/ops/$opId").isEmpty())
        assertEquals(ActionOutcome.SignIn, ActionOutcome.of(result))
    }

    @Test
    fun ssoRedirectAsksToSignIn() {
        val server = FakeServer().apply { on(Method.POST, "/api/ops", json(302, "")) }
        assertEquals(ActionOutcome.SignIn, ActionOutcome.of(run(server)))
    }

    @Test
    fun forbiddenShowsTheCodeNeverSignIn() {
        val server = FakeServer().apply { on(Method.POST, "/api/ops", json(403, """{"error":"csrf","message":"x"}""")) }
        assertEquals(ActionOutcome.Failed("csrf"), ActionOutcome.of(run(server)))
    }

    @Test
    fun timeoutServerErrorAndBudgetFail() {
        val timeout = FakeServer().apply { fail(Method.POST, "/api/ops") { SocketTimeoutException("read timed out") } }
        assertEquals(ActionOutcome.Failed(), ActionOutcome.of(run(timeout)))
        val error = FakeServer().apply { on(Method.POST, "/api/ops", json(500, "")) }
        assertEquals(ActionOutcome.Failed(), ActionOutcome.of(run(error)))
        assertEquals(ActionOutcome.Failed(), ActionOutcome.of(null))
    }

    @Test
    fun budgetCutsAHangingAction() {
        val started = System.nanoTime()
        assertNull(withBudget(50) { Thread.sleep(5_000); "late" })
        assertTrue((System.nanoTime() - started) / 1_000_000 < 2_000)
        assertEquals("ok", withBudget(1_000) { "ok" })
        assertNull(withBudget(1_000) { throw IllegalStateException("x") })
    }

    @Test
    fun budgetFitsTheGoAsyncWindow() {
        assertTrue(ActionReceiver.BUDGET_MS < 10_000)
        assertTrue(OpAction.WATCH_MS < ActionReceiver.BUDGET_MS)
    }
}
