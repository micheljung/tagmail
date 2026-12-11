package io.github.micheljung.tagmail.push

import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.util.Log
import io.github.micheljung.tagmail.Api
import io.github.micheljung.tagmail.ApiResult
import io.github.micheljung.tagmail.Method
import io.github.micheljung.tagmail.ShellHooks
import io.github.micheljung.tagmail.describe
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * AC13: is the app's own subscription row still there? A logout or an expired session
 * cascades it away on the server; the app notices here and re-registers (AC6). Uses only
 * `GET /api/push/subscriptions`, which the user's SSO gate leaves open.
 */
class Liveness(
    private val api: Api,
    private val store: PushStore,
    private val registration: Registration,
    private val alerts: Alerts,
    private val clock: () -> Long = System::currentTimeMillis,
) {
    enum class Trigger { START, RESUME, SIGNED_IN, DAILY }

    enum class Outcome { DISABLED, THROTTLED, ALIVE, REREGISTERED, SIGNED_OUT, FORBIDDEN, FAILED }

    fun check(trigger: Trigger): Outcome {
        if (!store.enabled) return Outcome.DISABLED
        val now = clock()
        if (trigger == Trigger.RESUME && now - store.lastCheckAt in 0 until RESUME_THROTTLE_MS) return Outcome.THROTTLED
        store.lastCheckAt = now
        val result = api.request(Method.GET, "/api/push/subscriptions")
        Log.i(TAG, "liveness trigger=$trigger status=${result.describe()}")
        return when (result) {
            ApiResult.SignedOut, is ApiResult.Gate -> {
                store.lastError = "liveness:" + result.describe()
                promptSignIn(now)
                Outcome.SIGNED_OUT
            }
            is ApiResult.Forbidden -> {
                store.lastError = "liveness:" + result.describe()
                if (onceADay(now)) alerts.failure(FAILURE_TAG, "Notification check failed (${result.code})", "/settings/notifications")
                Outcome.FORBIDDEN
            }
            is ApiResult.Failed -> {
                store.lastError = "liveness:" + result.describe()
                Outcome.FAILED
            }
            is ApiResult.Ok -> {
                store.lastPromptAt = 0
                val rows = Registration.parseList(result.body)
                    ?: return Outcome.FAILED.also { store.lastError = "liveness:unparsable" }
                val own = store.subscriptionId?.let { id -> rows.firstOrNull { it.id == id } }
                if (own != null && own.current) {
                    Outcome.ALIVE
                } else {
                    registration.register()
                    Outcome.REREGISTERED
                }
            }
        }
    }

    /** "Sign in to Tagmail", at most once a day. */
    private fun promptSignIn(now: Long) {
        if (onceADay(now)) alerts.signIn()
    }

    private fun onceADay(now: Long): Boolean {
        if (store.lastPromptAt != 0L && now - store.lastPromptAt in 0 until DAY_MS) return false
        store.lastPromptAt = now
        return true
    }

    companion object {
        private const val TAG = "Tagmail"
        const val FAILURE_TAG = "liveness-failed"
        val DAY_MS = TimeUnit.DAYS.toMillis(1)

        /** `onResume` fires often (dialogs, permission prompts); one check a minute is enough. */
        val RESUME_THROTTLE_MS = TimeUnit.MINUTES.toMillis(1)
    }
}

/** The thread the resumed app shows (AC5); only meaningful in the app's own process. */
object Foreground {
    @Volatile
    var thread: Long? = null
}

/** Push behaviour attached to the shell: suppression, cancel on open, liveness triggers. */
class PushHooks(context: Context) : ShellHooks {
    private val app = context.applicationContext

    @Volatile
    private var resumed = false

    override fun started() = check(Liveness.Trigger.START)

    override fun resumed(currentPath: String?) {
        resumed = true
        show(currentPath)
        check(Liveness.Trigger.RESUME)
    }

    override fun paused() {
        resumed = false
        Foreground.thread = null
    }

    override fun pathChanged(path: String?) {
        if (resumed) show(path)
    }

    override fun signedIn() = check(Liveness.Trigger.SIGNED_IN)

    private fun show(path: String?) {
        val thread = NotificationRules.threadOf(path)
        Foreground.thread = thread
        if (thread != null) Notifier(app).cancelThread(thread)
    }

    private fun check(trigger: Liveness.Trigger) = Background.run { PushGraph.liveness(app).check(trigger) }
}

/** The daily liveness check (24 h, network required), also when the app is never opened. */
class LivenessJob : JobService() {
    override fun onStartJob(params: JobParameters): Boolean {
        thread(name = "tagmail-liveness") {
            try {
                PushGraph.liveness(applicationContext).check(Liveness.Trigger.DAILY)
            } catch (e: RuntimeException) {
                Log.w("Tagmail", "liveness job failed ${e.javaClass.simpleName}")
            } finally {
                jobFinished(params, false)
            }
        }
        return true
    }

    override fun onStopJob(params: JobParameters): Boolean = true

    companion object {
        private const val JOB_ID = 1

        fun schedule(context: Context) {
            val scheduler = context.getSystemService(JobScheduler::class.java)
            if (scheduler.getPendingJob(JOB_ID) != null) return
            val job = JobInfo.Builder(JOB_ID, ComponentName(context, LivenessJob::class.java))
                .setPeriodic(TimeUnit.DAYS.toMillis(1))
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                .setPersisted(true)
                .build()
            // The daily check is a safety net: failing to schedule it must not stop notifications.
            try {
                scheduler.schedule(job)
            } catch (e: RuntimeException) {
                Log.w("Tagmail", "liveness job not scheduled ${e.javaClass.simpleName}")
            }
        }

        fun cancel(context: Context) = context.getSystemService(JobScheduler::class.java).cancel(JOB_ID)
    }
}
