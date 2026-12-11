package io.github.micheljung.tagmail.push

import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.Method
import io.github.micheljung.tagmail.RawResponse
import io.github.micheljung.tagmail.Transport
import java.io.IOException
import java.net.URL

/** A scripted server: replies per `"METHOD /path"`, consumed in order, the last one repeats. */
class FakeServer : Transport {
    data class Call(val method: Method, val path: String, val headers: Map<String, String>, val body: String?)

    val calls = mutableListOf<Call>()
    private val replies = mutableMapOf<String, ArrayDeque<() -> RawResponse>>()

    fun on(method: Method, path: String, vararg responses: RawResponse) {
        replies["${method.name} $path"] = ArrayDeque(responses.map { r -> { r } })
    }

    fun fail(method: Method, path: String, error: () -> IOException) {
        replies["${method.name} $path"] = ArrayDeque(listOf { throw error() })
    }

    fun calls(method: Method, path: String) = calls.filter { it.method == method && it.path == path }

    override fun execute(url: URL, method: Method, headers: Map<String, String>, body: ByteArray?): RawResponse {
        val path = url.file
        calls += Call(method, path, headers, body?.toString(Charsets.UTF_8))
        val queue = replies["${method.name} $path"] ?: return RawResponse(404, """{"error":"not_found"}""")
        val next = if (queue.size > 1) queue.removeFirst() else queue.first()
        return next()
    }

    fun api(cookie: String? = "tagmail_session=secret") =
        Api("https://mail.example.ch", "TagmailAndroid/1.0 (Android 16)", { cookie }, this)
}

fun json(status: Int, body: String) = RawResponse(status, body)

class MemoryPushStore : PushStore {
    override var enabled = false
    override var preview = true
    override var subscriptionId: Long? = null
    override var endpoint: String? = null
    override var lastPushAt = 0L
    override var lastError: String? = null
    override var lastCheckAt = 0L
    override var lastPromptAt = 0L
}

class FakeAlerts(private val log: MutableList<String> = mutableListOf()) : Alerts {
    val events: List<String> get() = log

    override fun signIn() {
        log += "signIn"
    }

    override fun failure(tag: String, title: String, url: String) {
        log += "failure:$title"
    }

    override fun duplicate() {
        log += "duplicate"
    }
}

/** Records calls; [onRegister] plays the distributor (redelivers `onNewEndpoint`). */
class FakeConnector(private val log: MutableList<String> = mutableListOf()) : Connector {
    var onRegister: (String) -> Unit = {}
    var onUnregister: () -> Unit = {}
    val events: List<String> get() = log

    override fun register(vapid: String) {
        log += "register:$vapid"
        onRegister(vapid)
    }

    override fun unregister() {
        log += "unregister"
        onUnregister()
    }
}

fun fixture(name: String): String =
    requireNotNull(FakeServer::class.java.classLoader!!.getResource(name)) { "fixture $name" }.readText()
