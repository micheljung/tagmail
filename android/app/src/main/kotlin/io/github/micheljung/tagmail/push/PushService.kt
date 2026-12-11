package io.github.micheljung.tagmail.push

import android.util.Log
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage
import org.unifiedpush.android.connector.PushService as UnifiedPushService

/**
 * UnifiedPush events. The connector decrypts the RFC 8291 Web Push (A1); the plaintext is
 * the same `PushPayloadDto` the service worker gets. Never logs endpoints, keys or content.
 */
class PushService : UnifiedPushService() {
    override fun onMessage(message: PushMessage, instance: String) {
        val push = if (message.decrypted) Payload.parse(message.content.toString(Charsets.UTF_8)) else Push.Unknown
        Log.i(TAG, "push decrypted=${message.decrypted} kind=${push.javaClass.simpleName}")
        PushGraph.store(this).lastPushAt = System.currentTimeMillis()
        Notifier(this).show(NotificationRules.specs(push, Foreground.thread))
    }

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val keys = endpoint.pubKeySet
        Log.i(TAG, "new endpoint keys=${keys != null}")
        if (keys == null) {
            PushGraph.store(this).lastError = "endpoint:no-keys"
            return
        }
        val url = endpoint.url
        val app = applicationContext
        Background.run { PushGraph.registration(app).onNewEndpoint(url, keys.pubKey, keys.auth) }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        Log.i(TAG, "registration failed reason=$reason")
        PushGraph.store(this).lastError = "distributor:$reason"
    }

    override fun onUnregistered(instance: String) {
        Log.i(TAG, "unregistered by the distributor")
        val app = applicationContext
        Background.run {
            PushGraph.registration(app).onUnregistered()
            LivenessJob.cancel(app)
        }
    }

    private companion object {
        const val TAG = "Tagmail"
    }
}
