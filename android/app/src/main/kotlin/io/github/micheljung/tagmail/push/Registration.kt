package io.github.micheljung.tagmail.push

import android.content.Context
import android.os.Build
import android.util.Log
import androidx.core.content.edit
import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.ApiResult
import io.github.micheljung.tagmail.BuildConfig
import io.github.micheljung.tagmail.CookieCredentials
import io.github.micheljung.tagmail.Method
import io.github.micheljung.tagmail.describe
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import org.unifiedpush.android.connector.UnifiedPush
import java.util.concurrent.Executors

/**
 * The app's push state, in app-private storage (no backup). The endpoint is kept only to
 * send it as `oldEndpoint` when the distributor rotates it; keys stay in the connector.
 */
interface PushStore {
    var enabled: Boolean

    /** Show sender and subject; asked once when enabling, re-sent on every registration. */
    var preview: Boolean
    var subscriptionId: Long?
    var endpoint: String?

    /** Wall-clock millis of the last push received (0 = never). */
    var lastPushAt: Long

    /** Status or error code of the last failure, never content. */
    var lastError: String?

    /** Wall-clock millis of the last liveness check and of the last sign-in prompt. */
    var lastCheckAt: Long
    var lastPromptAt: Long
}

class PrefsPushStore(context: Context) : PushStore {
    private val prefs = context.applicationContext.getSharedPreferences("push", Context.MODE_PRIVATE)

    override var enabled: Boolean
        get() = prefs.getBoolean("enabled", false)
        set(v) = prefs.edit { putBoolean("enabled", v) }
    override var preview: Boolean
        get() = prefs.getBoolean("preview", true)
        set(v) = prefs.edit { putBoolean("preview", v) }
    override var subscriptionId: Long?
        get() = prefs.getLong("subscriptionId", 0L).takeIf { it > 0 }
        set(v) = prefs.edit { if (v == null) remove("subscriptionId") else putLong("subscriptionId", v) }
    override var endpoint: String?
        get() = prefs.getString("endpoint", null)
        set(v) = prefs.edit { if (v == null) remove("endpoint") else putString("endpoint", v) }
    override var lastPushAt: Long
        get() = prefs.getLong("lastPushAt", 0L)
        set(v) = prefs.edit { putLong("lastPushAt", v) }
    override var lastError: String?
        get() = prefs.getString("lastError", null)
        set(v) = prefs.edit { if (v == null) remove("lastError") else putString("lastError", v) }
    override var lastCheckAt: Long
        get() = prefs.getLong("lastCheckAt", 0L)
        set(v) = prefs.edit { putLong("lastCheckAt", v) }
    override var lastPromptAt: Long
        get() = prefs.getLong("lastPromptAt", 0L)
        set(v) = prefs.edit { putLong("lastPromptAt", v) }
}

/** The UnifiedPush connector, replaceable in tests. */
interface Connector {
    /** Registers (again); the connector answers with `onNewEndpoint` (endpoint and keys). */
    fun register(vapid: String)
    fun unregister()
}

class UnifiedPushConnector(context: Context) : Connector {
    private val app = context.applicationContext

    override fun register(vapid: String) =
        UnifiedPush.register(app, INSTANCE, "Tagmail", vapid)

    override fun unregister() = UnifiedPush.unregister(app, INSTANCE)

    private companion object {
        const val INSTANCE = "default"
    }
}

/**
 * Server side of the push subscription (AC6, AC12): key, register, post the endpoint, delete.
 * Re-registration never replays stored keys: it registers with the connector again, which
 * redelivers `onNewEndpoint` (verified in Step 0c), and [onNewEndpoint] posts it.
 */
class Registration(
    private val api: Api,
    private val store: PushStore,
    private val connector: Connector,
    private val alerts: Alerts,
) {
    /** User turned notifications on (permission and distributor already settled). */
    fun enable(preview: Boolean): ApiResult {
        store.preview = preview
        store.enabled = true
        return register()
    }

    /** `GET /api/push/key`, then `register(vapid)`. Also the re-registration path. */
    fun register(): ApiResult {
        val key = api.request(Method.GET, "/api/push/key")
        val vapid = (key as? ApiResult.Ok)?.json()?.optString("publicKey")?.takeIf { it.isNotEmpty() }
        if (vapid == null) {
            store.lastError = "key:" + key.describe()
            return if (key is ApiResult.Ok) ApiResult.Failed(status = key.status) else key
        }
        try {
            connector.register(vapid)
        } catch (e: Exception) {
            // UnifiedPush.VapidNotValidException is checked; anything else is a connector bug.
            store.lastError = "register:" + e.javaClass.simpleName
            return ApiResult.Failed(io = e.javaClass.simpleName)
        }
        return key
    }

    /** The connector's `onNewEndpoint`: post endpoint, keys, the stored preview and a rotated `oldEndpoint`. */
    fun onNewEndpoint(endpoint: String, p256dh: String, auth: String): ApiResult? {
        if (!store.enabled) return null
        val body = JSONObject()
            .put("endpoint", endpoint)
            .put("keys", JSONObject().put("p256dh", p256dh).put("auth", auth))
            .put("preview", store.preview)
        store.endpoint?.takeIf { it != endpoint }?.let { body.put("oldEndpoint", it) }
        val result = api.request(Method.POST, "/api/push/subscriptions", body)
        Log.i(TAG, "subscribe status=${result.describe()}")
        when (result) {
            is ApiResult.Ok -> {
                val id = result.json()?.optLong("id", 0L)?.takeIf { it > 0 }
                if (id == null) {
                    store.lastError = "subscribe:no-id"
                    return result
                }
                store.subscriptionId = id
                store.endpoint = endpoint
                store.lastError = null
                checkDuplicates(id)
            }
            ApiResult.SignedOut, is ApiResult.Gate -> {
                store.lastError = "subscribe:" + result.describe()
                alerts.signIn()
            }
            else -> store.lastError = "subscribe:" + result.describe()
        }
        return result
    }

    /** User turned notifications off: delete the server row, then unregister. */
    fun disable() {
        store.enabled = false
        deleteRow()
        try {
            connector.unregister()
        } catch (e: RuntimeException) {
            Log.i(TAG, "unregister failed ${e.javaClass.simpleName}")
        }
    }

    /** The distributor dropped the app: delete the server row. */
    fun onUnregistered() {
        store.enabled = false
        deleteRow()
    }

    private fun deleteRow() {
        val id = store.subscriptionId
        if (id != null) {
            val result = api.request(Method.DELETE, "/api/push/subscriptions/$id")
            Log.i(TAG, "unsubscribe status=${result.describe()}")
            if (result !is ApiResult.Ok) store.lastError = "unsubscribe:" + result.describe()
        }
        store.subscriptionId = null
        store.endpoint = null
    }

    /** AC12: warn when an Android browser also gets push for this user. */
    private fun checkDuplicates(ownId: Long) {
        val list = api.request(Method.GET, "/api/push/subscriptions")
        if (list is ApiResult.Ok && otherAndroidBrowser(parseList(list.body), ownId)) alerts.duplicate()
    }

    /** A row of `GET /api/push/subscriptions` (only what the app reads). */
    data class Row(val id: Long, val current: Boolean, val userAgent: String?)

    companion object {
        private const val TAG = "Tagmail"

        fun parseList(body: String): List<Row>? = try {
            val array = JSONArray(body)
            (0 until array.length()).mapNotNull { i ->
                array.optJSONObject(i)?.let { o ->
                    Row(o.optLong("id", 0L), o.optBoolean("current", false), o.optString("userAgent").takeIf { it.isNotEmpty() })
                }
            }
        } catch (_: JSONException) {
            null
        }

        fun otherAndroidBrowser(rows: List<Row>?, ownId: Long): Boolean = rows.orEmpty().any { row ->
            val ua = row.userAgent ?: return@any false
            row.id != ownId && ua.contains("Android") && !ua.startsWith(USER_AGENT_PRODUCT + "/")
        }

        const val USER_AGENT_PRODUCT = "TagmailAndroid"
    }
}

/** One background thread for registration and liveness, so they never race each other. */
object Background {
    private val executor = Executors.newSingleThreadExecutor { r -> Thread(r, "tagmail-push").apply { isDaemon = true } }

    fun run(block: () -> Unit) {
        executor.execute {
            try {
                block()
            } catch (e: RuntimeException) {
                Log.w("Tagmail", "background task failed ${e.javaClass.simpleName}")
            }
        }
    }
}

/** Production wiring. */
object PushGraph {
    fun api(): Api = Api(
        BuildConfig.ORIGIN,
        Api.userAgent(Registration.USER_AGENT_PRODUCT, BuildConfig.VERSION_NAME, Build.VERSION.RELEASE),
        CookieCredentials(BuildConfig.ORIGIN),
    )

    fun store(context: Context): PushStore = PrefsPushStore(context)

    fun registration(context: Context): Registration =
        Registration(api(), store(context), UnifiedPushConnector(context), Notifier(context))

    fun liveness(context: Context): Liveness =
        Liveness(api(), store(context), registration(context), Notifier(context))
}
