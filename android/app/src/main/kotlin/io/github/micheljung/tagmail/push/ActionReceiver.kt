package io.github.micheljung.tagmail.push

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.SystemClock
import android.util.Log
import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.ApiResult
import io.github.micheljung.tagmail.Method
import io.github.micheljung.tagmail.describe
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.ExecutionException
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import kotlin.concurrent.thread

/** The only two mail ops a notification may send. Delete is `trash`, never a permanent delete. */
enum class OpKind(val wire: String, val label: String, val failureTitle: String) {
    MARK_READ("markRead", "Mark read", "Couldn't mark as read"),
    TRASH("trash", "Delete", "Couldn't delete"),
}

/** `POST /api/ops`, then watch `GET /api/ops/{opId}` every [POLL_MS] for up to [WATCH_MS]. */
object OpAction {
    const val WATCH_MS = 5_000L
    const val POLL_MS = 500L

    /** [post] is the submit result; [state] the last op status seen (`done`, `pending`, `failed`) or null. */
    data class Result(val post: ApiResult, val state: String?)

    fun body(kind: OpKind, threadId: Long, opId: String): JSONObject = JSONObject()
        .put("opId", opId)
        .put("kind", kind.wire)
        .put("threadIds", JSONArray().put(threadId))

    fun run(
        api: Api,
        kind: OpKind,
        threadId: Long,
        opId: String = UUID.randomUUID().toString(),
        now: () -> Long = SystemClock::elapsedRealtime,
        sleep: (Long) -> Unit = Thread::sleep,
    ): Result {
        val post = api.request(Method.POST, "/api/ops", body(kind, threadId, opId))
        if (post !is ApiResult.Ok) return Result(post, null)
        var state = "pending"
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

/** What the user sees after an action. */
sealed interface ActionOutcome {
    /** `done` or still `pending`: the notification closes. */
    data object Done : ActionOutcome

    /** 401 or the SSO gate: "Sign in to Tagmail"; the original stays. */
    data object SignIn : ActionOutcome

    /** Failure notification; [code] only for a 403 (`csrf`, ...). The original stays. */
    data class Failed(val code: String? = null) : ActionOutcome

    companion object {
        /** [result] null: the budget ran out. */
        fun of(result: OpAction.Result?): ActionOutcome {
            val post = result?.post ?: return Failed()
            return when (post) {
                ApiResult.SignedOut, is ApiResult.Gate -> SignIn
                is ApiResult.Forbidden -> Failed(post.code)
                is ApiResult.Failed -> Failed()
                is ApiResult.Ok -> if (result.state == "failed") Failed() else Done
            }
        }
    }
}

/** Runs [block] on its own thread and gives up after [budgetMs] (null), so `goAsync` always finishes in time. */
fun <T> withBudget(budgetMs: Long, block: () -> T): T? {
    val task = FutureTask(block)
    thread(name = "tagmail-action-work", isDaemon = true) { task.run() }
    return try {
        task.get(budgetMs, TimeUnit.MILLISECONDS)
    } catch (_: TimeoutException) {
        task.cancel(true)
        null
    } catch (_: ExecutionException) {
        null
    }
}

/**
 * Mark read / Delete from a notification, run with the app closed: reads the session
 * cookie in this (possibly fresh) process and sends the op natively. Not exported.
 */
class ActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val app = context.applicationContext
        val kind = OpKind.entries.firstOrNull { it.name == intent.getStringExtra(EXTRA_KIND) } ?: return
        val threadId = intent.getLongExtra(EXTRA_THREAD_ID, -1L)
        val tag = intent.getStringExtra(EXTRA_TAG) ?: return
        if (threadId <= 0) return
        val pending = goAsync()
        thread(name = "tagmail-action") {
            try {
                val api = PushGraph.api()
                val outcome = ActionOutcome.of(withBudget(BUDGET_MS) { OpAction.run(api, kind, threadId) }?.also {
                    Log.i(TAG, "action kind=${kind.wire} post=${it.post.describe()} state=${it.state}")
                })
                report(app, kind, threadId, tag, outcome)
            } finally {
                pending.finish()
            }
        }
    }

    private fun report(app: Context, kind: OpKind, threadId: Long, tag: String, outcome: ActionOutcome) {
        Log.i(TAG, "action kind=${kind.wire} outcome=$outcome")
        val notifier = Notifier(app)
        when (outcome) {
            ActionOutcome.Done -> notifier.cancel(tag)
            ActionOutcome.SignIn -> {
                PushGraph.store(app).lastError = "action:sign-in"
                notifier.signIn()
            }
            is ActionOutcome.Failed -> {
                PushGraph.store(app).lastError = "action:" + (outcome.code ?: "failed")
                val title = kind.failureTitle + (outcome.code?.let { " ($it)" } ?: "")
                notifier.failure("failed-$tag", title, "/thread/$threadId")
            }
        }
    }

    companion object {
        private const val TAG = "Tagmail"

        /** `goAsync` total; each request has an 8 s timeout (`Api.TIMEOUT_MS`). */
        const val BUDGET_MS = 9_000L
        const val EXTRA_KIND = "kind"
        const val EXTRA_THREAD_ID = "threadId"
        const val EXTRA_TAG = "tag"

        /** Explicit and immutable, to this non-exported receiver. */
        fun pendingIntent(context: Context, kind: OpKind, threadId: Long, tag: String): PendingIntent {
            val intent = Intent(context, ActionReceiver::class.java)
                .setAction(ACTION_PREFIX + kind.name)
                .putExtra(EXTRA_KIND, kind.name)
                .putExtra(EXTRA_THREAD_ID, threadId)
                .putExtra(EXTRA_TAG, tag)
            return PendingIntent.getBroadcast(
                context,
                (tag + kind.name).hashCode(),
                intent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
        }

        private const val ACTION_PREFIX = "io.github.micheljung.tagmail.action."
    }
}
