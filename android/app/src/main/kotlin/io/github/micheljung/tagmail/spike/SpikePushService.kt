package io.github.micheljung.tagmail.spike

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.edit
import io.github.micheljung.tagmail.ActionReceiver
import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.ApiResult
import io.github.micheljung.tagmail.BuildConfig
import io.github.micheljung.tagmail.CookieCredentials
import io.github.micheljung.tagmail.Method
import io.github.micheljung.tagmail.OpKind
import io.github.micheljung.tagmail.R
import io.github.micheljung.tagmail.describe
import org.json.JSONException
import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage
import kotlin.concurrent.thread

class SpikePushService : PushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val app = applicationContext
        val prefs = app.getSharedPreferences(Probe.PREFS, Context.MODE_PRIVATE)
        val count = prefs.getInt(KEY_ENDPOINT_COUNT, 0) + 1
        val same = prefs.getString(KEY_ENDPOINT, null) == endpoint.url
        prefs.edit {
            putInt(KEY_ENDPOINT_COUNT, count)
            putString(KEY_ENDPOINT, endpoint.url)
        }
        val keys = endpoint.pubKeySet
        Probe.log(
            app,
            "onNewEndpoint n=$count sameAsPrevious=$same temporary=${endpoint.temporary} " +
                "keys=${keys != null} endpointLen=${endpoint.url.length} ${Probe.markers()}",
        )
        if (keys == null) return
        thread(name = "spike-subscribe") {
            val body = JSONObject()
                .put("endpoint", endpoint.url)
                .put("keys", JSONObject().put("p256dh", keys.pubKey).put("auth", keys.auth))
            val api = Api(BuildConfig.ORIGIN, Probe.userAgent(), CookieCredentials(BuildConfig.ORIGIN))
            val result = api.request(Method.POST, "/api/push/subscriptions", body)
            val id = (result as? ApiResult.Ok)?.json()?.optLong("id", -1L) ?: -1L
            if (id > 0) prefs.edit { putLong(KEY_SUBSCRIPTION_ID, id) }
            Probe.log(app, "subscribe status=${result.describe()} id=$id")
        }
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val app = applicationContext
        val kind = if (message.decrypted) kindOf(message.content) else null
        val line = "onMessage ${Probe.markers()} contentLen=${message.content.size} " +
            "decrypted=${message.decrypted} kind=$kind"
        Probe.log(app, line)
        notify(app, line)
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        Probe.log(applicationContext, "onRegistrationFailed reason=$reason")
    }

    override fun onUnregistered(instance: String) {
        Probe.log(applicationContext, "onUnregistered")
    }

    override fun onTempUnavailable(instance: String) {
        Probe.log(applicationContext, "onTempUnavailable")
    }

    private fun kindOf(content: ByteArray): String? = try {
        JSONObject(content.toString(Charsets.UTF_8)).optString("kind").takeIf { it.isNotEmpty() }
    } catch (_: JSONException) {
        "unparsable"
    }

    private fun notify(app: Context, line: String) {
        if (Build.VERSION.SDK_INT >= 33 &&
            app.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            Probe.log(app, "notify skipped: POST_NOTIFICATIONS not granted")
            return
        }
        val prefs = app.getSharedPreferences(Probe.PREFS, Context.MODE_PRIVATE)
        val id = prefs.getInt(KEY_NOTIFICATION_COUNT, 0) + 1
        prefs.edit { putInt(KEY_NOTIFICATION_COUNT, id) }
        val threadId = prefs.getLong(KEY_THREAD_ID, -1L)
        val action = Intent(app, ActionReceiver::class.java)
            .putExtra(ActionReceiver.EXTRA_KIND, OpKind.MARK_READ.name)
            .putExtra(ActionReceiver.EXTRA_THREAD_ID, threadId)
            .putExtra(ActionReceiver.EXTRA_NOTIFICATION_ID, id)
        val pending = PendingIntent.getBroadcast(app, id, action, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val n = NotificationCompat.Builder(app, Probe.CHANNEL)
            .setSmallIcon(R.drawable.ic_spike)
            .setContentTitle("Spike push #$id")
            .setContentText(line)
            .setStyle(NotificationCompat.BigTextStyle().bigText(line))
            .addAction(0, "Mark read", pending)
            .build()
        NotificationManagerCompat.from(app).notify(id, n)
    }

    companion object {
        const val KEY_ENDPOINT = "endpoint"
        const val KEY_ENDPOINT_COUNT = "endpointCount"
        const val KEY_SUBSCRIPTION_ID = "subscriptionId"
        const val KEY_NOTIFICATION_COUNT = "notificationCount"
        const val KEY_THREAD_ID = "threadId"
    }
}
