package io.github.micheljung.tagmail.push

import android.Manifest
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import io.github.micheljung.tagmail.MainActivity
import io.github.micheljung.tagmail.R
import java.text.DateFormat
import java.util.Date

/** What one notification shows. [thread] set = a per-thread notification with Mark read and Delete. */
data class NotificationSpec(
    val tag: String,
    val title: String,
    val body: String,
    /** In-app path the tap opens. */
    val url: String,
    /** Sound/vibration; only the newest of a push alerts. */
    val alert: Boolean,
    val thread: PushThread? = null,
)

/** The notification rules (pure): one per thread, newest first, summary only for `unlisted > 0`. */
object NotificationRules {
    const val GENERIC_TAG = "tagmail"
    const val SUMMARY_TAG = "inbox-summary"
    const val GENERIC_TITLE = "New mail"

    fun threadTag(accountId: Long, threadId: Long) = "thread-$accountId-$threadId"

    /** The thread id of an in-app path `/thread/{id}`, else null. */
    fun threadOf(path: String?): Long? =
        path?.let { Regex("^/thread/([0-9]{1,18})(/.*)?$").find(it) }?.groupValues?.get(1)?.toLongOrNull()?.takeIf { it > 0 }

    /**
     * Specs for [push]. [visibleThread] is the thread the resumed app shows: it gets no
     * notification (AC5), and the next one alerts instead.
     */
    fun specs(push: Push, visibleThread: Long?): List<NotificationSpec> = when (push) {
        is Push.NewMail -> if (push.threads.isEmpty()) listOf(generic()) else newMail(push, visibleThread)
        is Push.Test -> listOf(NotificationSpec(GENERIC_TAG, "Test notification", "", push.url, alert = true))
        is Push.Reminder -> listOf(
            NotificationSpec(
                push.alarmTag,
                push.title ?: "Reminder",
                if (push.start > 0) "Starts " + DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(push.start * 1000)) else "",
                push.url,
                alert = true,
            ),
        )
        Push.Unknown -> listOf(generic())
    }

    private fun generic() = NotificationSpec(GENERIC_TAG, GENERIC_TITLE, "", Payload.FALLBACK_URL, alert = true)

    private fun newMail(push: Push.NewMail, visibleThread: Long?): List<NotificationSpec> {
        val shown = push.threads.filter { it.threadId != visibleThread }
        val threads = shown.mapIndexed { i, t ->
            NotificationSpec(
                threadTag(t.accountId, t.threadId),
                t.from ?: GENERIC_TITLE,
                t.subject ?: "",
                "/thread/${t.threadId}",
                alert = i == 0,
                thread = t,
            )
        }
        val summary = if (push.unlisted > 0) {
            val n = push.unlisted
            listOf(
                NotificationSpec(
                    SUMMARY_TAG,
                    if (n == 1) "1 more conversation" else "$n more conversations",
                    "",
                    Payload.FALLBACK_URL,
                    alert = threads.isEmpty(),
                ),
            )
        } else {
            emptyList()
        }
        return threads + summary
    }
}

/** Notifications that are not mail: sign-in, failures, the duplicate warning. */
interface Alerts {
    /** "Sign in to Tagmail" (401 or the SSO gate); tap opens the login page. */
    fun signIn()

    fun failure(tag: String, title: String, url: String)

    /** AC12: an Android browser also has push on. */
    fun duplicate()
}

/** Posts [NotificationSpec]s and [Alerts] through `NotificationManagerCompat`. */
class Notifier(context: Context) : Alerts {
    private val app = context.applicationContext
    private val manager = NotificationManagerCompat.from(app)

    init {
        manager.createNotificationChannel(
            NotificationChannelCompat.Builder(CHANNEL_MAIL, NotificationManagerCompat.IMPORTANCE_HIGH)
                .setName(app.getString(R.string.channel_mail))
                .build(),
        )
        manager.createNotificationChannel(
            NotificationChannelCompat.Builder(CHANNEL_STATUS, NotificationManagerCompat.IMPORTANCE_DEFAULT)
                .setName(app.getString(R.string.channel_status))
                .build(),
        )
    }

    fun show(specs: List<NotificationSpec>) = specs.forEach(::show)

    fun show(spec: NotificationSpec) {
        val builder = base(CHANNEL_MAIL, spec.tag, spec.title, spec.body, spec.url)
            .setCategory(NotificationCompat.CATEGORY_EMAIL)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(
                NotificationCompat.Builder(app, CHANNEL_MAIL)
                    .setSmallIcon(R.drawable.ic_stat_tagmail)
                    .setColor(app.getColor(R.color.tagmail_blue))
                    .setContentTitle(NotificationRules.GENERIC_TITLE)
                    .build(),
            )
            .setSilent(!spec.alert)
        spec.thread?.let { t ->
            OpKind.entries.forEach { kind -> builder.addAction(0, kind.label, ActionReceiver.pendingIntent(app, kind, t.threadId, spec.tag)) }
        }
        post(spec.tag, builder)
    }

    /** Opening a thread in the app clears its notifications (AC5). */
    fun cancelThread(threadId: Long) {
        if (!permitted()) return
        manager.activeNotifications
            .filter { it.tag?.startsWith("thread-") == true && it.tag.endsWith("-$threadId") }
            .forEach { manager.cancel(it.tag, it.id) }
    }

    fun cancel(tag: String) = manager.cancel(tag, ID)

    override fun signIn() = post(
        SIGN_IN_TAG,
        base(CHANNEL_STATUS, SIGN_IN_TAG, app.getString(R.string.sign_in_title), app.getString(R.string.sign_in_text), "/login"),
    )

    override fun failure(tag: String, title: String, url: String) =
        post(tag, base(CHANNEL_STATUS, tag, title, "", url))

    override fun duplicate() = post(
        DUPLICATE_TAG,
        base(CHANNEL_STATUS, DUPLICATE_TAG, app.getString(R.string.duplicate_title), app.getString(R.string.duplicate_text), "/settings/notifications"),
    )

    private fun base(channel: String, tag: String, title: String, body: String, url: String): NotificationCompat.Builder =
        NotificationCompat.Builder(app, channel)
            .setSmallIcon(R.drawable.ic_stat_tagmail)
            .setColor(app.getColor(R.color.tagmail_blue))
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setAutoCancel(true)
            .setContentIntent(open(tag, url))

    /** Explicit, immutable: opens [MainActivity] at [url] (an in-app path). */
    private fun open(tag: String, url: String): PendingIntent {
        val intent = Intent(app, MainActivity::class.java)
            .putExtra(MainActivity.EXTRA_URL, url)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return PendingIntent.getActivity(app, tag.hashCode(), intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    private fun permitted(): Boolean =
        Build.VERSION.SDK_INT < 33 ||
            app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun post(tag: String, builder: NotificationCompat.Builder) {
        if (!permitted()) return
        try {
            manager.notify(tag, ID, builder.build())
        } catch (_: SecurityException) {
            // Permission revoked meanwhile.
        }
    }

    companion object {
        const val CHANNEL_MAIL = "new_mail"
        const val CHANNEL_STATUS = "status"
        const val ID = 1
        const val SIGN_IN_TAG = "sign-in"
        const val DUPLICATE_TAG = "duplicate"
    }
}
