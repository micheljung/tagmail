package io.github.micheljung.tagmail

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import io.github.micheljung.tagmail.spike.Probe
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID
import kotlin.concurrent.thread

/** The only two mail ops a notification may send. Delete is `trash`, never a permanent delete. */
enum class OpKind(val wire: String) {
    MARK_READ("markRead"),
    TRASH("trash"),
}

/** `POST /api/ops`, then watch `GET /api/ops/{opId}` for up to [WATCH_MS]. */
object OpAction {
    const val WATCH_MS = 5_000L
    const val POLL_MS = 500L

    /** [post] is the submit result; [state] the last op status seen (`done`, `pending`, `failed`) or null. */
    data class Result(val post: ApiResult, val state: String?)

    fun run(
        api: Api,
        kind: OpKind,
        threadId: Long,
        opId: String = UUID.randomUUID().toString(),
        now: () -> Long = SystemClock::elapsedRealtime,
        sleep: (Long) -> Unit = Thread::sleep,
    ): Result {
        val body = JSONObject()
            .put("opId", opId)
            .put("kind", kind.wire)
            .put("threadIds", JSONArray().put(threadId))
        val post = api.request(Method.POST, "/api/ops", body)
        if (post !is ApiResult.Ok) return Result(post, null)
        var state: String? = "pending"
        val deadline = now() + WATCH_MS
        while (now() < deadline) {
            val got = api.request(Method.GET, "/api/ops/$opId")
            if (got is ApiResult.Ok) {
                state = got.json()?.optString("status")?.takeIf { it.isNotEmpty() } ?: state
                if (state == "done" || state == "failed") break
            }
            sleep(POLL_MS)
        }
        return Result(post, state)
    }
}

/**
 * Notification action, run with the app closed: reads the session cookie in
 * this (possibly fresh) process and sends the op natively. Not exported.
 */
class ActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val app = context.applicationContext
        val kind = OpKind.entries.firstOrNull { it.name == intent.getStringExtra(EXTRA_KIND) } ?: return
        val threadId = intent.getLongExtra(EXTRA_THREAD_ID, -1L)
        val notificationId = intent.getIntExtra(EXTRA_NOTIFICATION_ID, 0)
        Probe.log(app, "action tap kind=${kind.wire} ${Probe.markers()} threadId=${threadId > 0}")
        val pending = goAsync()
        thread(name = "tagmail-action") {
            try {
                handle(app, kind, threadId, notificationId)
            } catch (e: RuntimeException) {
                Probe.log(app, "action crashed ${e.javaClass.simpleName} ${Probe.markers()}")
            } finally {
                pending.finish()
            }
        }
    }

    private fun handle(app: Context, kind: OpKind, threadId: Long, notificationId: Int) {
        val credentials = CookieCredentials(BuildConfig.ORIGIN)
        val cookie = credentials.cookieHeader()
        val cookieLine = "cookie=${cookie != null} cookieLen=${cookie?.length ?: 0} " +
            "cookieReadMs=${credentials.lastReadMs} mainThread=${credentials.lastReadOnMainThread}"
        if (threadId <= 0) {
            result(app, notificationId, "${Probe.markers()} $cookieLine ops=skipped state=no-thread-id")
            return
        }
        val api = Api(BuildConfig.ORIGIN, Probe.userAgent(), credentials)
        val outcome = OpAction.run(api, kind, threadId)
        result(app, notificationId, "${Probe.markers()} $cookieLine ops=${outcome.post.describe()} state=${outcome.state}")
    }

    private fun result(app: Context, notificationId: Int, line: String) {
        Probe.log(app, "action result $line")
        if (Build.VERSION.SDK_INT >= 33 &&
            app.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) !=
            android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val n = NotificationCompat.Builder(app, Probe.CHANNEL)
            .setSmallIcon(R.drawable.ic_spike)
            .setContentTitle("Mark read result")
            .setContentText(line)
            .setStyle(NotificationCompat.BigTextStyle().bigText(line))
            .build()
        NotificationManagerCompat.from(app).notify(notificationId + RESULT_OFFSET, n)
    }

    companion object {
        const val EXTRA_KIND = "kind"
        const val EXTRA_THREAD_ID = "threadId"
        const val EXTRA_NOTIFICATION_ID = "notificationId"
        private const val RESULT_OFFSET = 100_000
    }
}
