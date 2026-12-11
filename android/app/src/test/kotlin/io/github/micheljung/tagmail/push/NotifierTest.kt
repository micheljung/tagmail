package io.github.micheljung.tagmail.push

import android.Manifest
import android.app.Application
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import org.robolectric.RuntimeEnvironment
import io.github.micheljung.tagmail.MainActivity
import io.github.micheljung.tagmail.R
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf

/** AC2 (intent → URL), AC8 (posted shape), AC14 (explicit immutable PendingIntents). */
@RunWith(RobolectricTestRunner::class)
class NotifierTest {
    private val app: Application = RuntimeEnvironment.getApplication()
    private val manager = app.getSystemService(NotificationManager::class.java)
    private lateinit var notifier: Notifier

    @Before
    fun setUp() {
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        notifier = Notifier(app)
    }

    private fun posted(tag: String): Notification? = shadowOf(manager).getNotification(tag, Notifier.ID)

    private fun show(fixtureName: String, visible: Long? = null) =
        notifier.show(NotificationRules.specs(Payload.parse(fixture(fixtureName)), visible))

    private fun PendingIntent.assertImmutable() =
        assertTrue(shadowOf(this).flags and PendingIntent.FLAG_IMMUTABLE != 0)

    @Test
    fun perThreadNotificationsHaveTheTagIconColourAndTwoActions() {
        show("unlisted.json")
        assertEquals(5, shadowOf(manager).allNotifications.size)
        val n = posted("thread-1-204")!!
        assertEquals(R.drawable.ic_stat_tagmail, n.smallIcon.resId)
        assertEquals(0xFF2350C8.toInt(), n.color)
        assertEquals(Notification.VISIBILITY_PRIVATE, n.visibility)
        assertEquals("New mail", n.publicVersion.extras.getString(Notification.EXTRA_TITLE))
        assertNull(n.publicVersion.actions)
        assertEquals("Sender4", n.extras.getString(Notification.EXTRA_TITLE))
        assertEquals(listOf("Mark read", "Delete"), n.actions.map { it.title.toString() })
        assertEquals(Notification.GROUP_ALERT_ALL, n.groupAlertBehavior)
        assertEquals("only the newest alerts", Notification.GROUP_ALERT_SUMMARY, posted("thread-1-203")!!.groupAlertBehavior)
        val summary = posted("inbox-summary")!!
        assertEquals("3 more conversations", summary.extras.getString(Notification.EXTRA_TITLE))
        assertNull(summary.actions)
    }

    @Test
    fun actionsAreExplicitImmutableBroadcastsToTheReceiver() {
        show("three-threads.json")
        val (markRead, delete) = posted("thread-1-102")!!.actions.map { it.actionIntent }
        for ((pi, kind) in listOf(markRead to OpKind.MARK_READ, delete to OpKind.TRASH)) {
            pi.assertImmutable()
            val shadow = shadowOf(pi)
            assertTrue(shadow.isBroadcast)
            val intent = shadow.savedIntent
            assertEquals(ActionReceiver::class.java.name, intent.component!!.className)
            assertEquals(app.packageName, intent.component!!.packageName)
            assertEquals(kind.name, intent.getStringExtra(ActionReceiver.EXTRA_KIND))
            assertEquals(102L, intent.getLongExtra(ActionReceiver.EXTRA_THREAD_ID, 0))
            assertEquals("thread-1-102", intent.getStringExtra(ActionReceiver.EXTRA_TAG))
        }
    }

    @Test
    fun tapOpensTheThreadInMainActivity() {
        show("three-threads.json")
        val pi = posted("thread-1-101")!!.contentIntent
        pi.assertImmutable()
        val intent = shadowOf(pi).savedIntent
        assertTrue(shadowOf(pi).isActivity)
        assertEquals(MainActivity::class.java.name, intent.component!!.className)
        assertEquals("/thread/101", intent.getStringExtra(MainActivity.EXTRA_URL))
        assertEquals("/thread/103", shadowOf(posted("thread-1-103")!!.contentIntent).savedIntent.getStringExtra(MainActivity.EXTRA_URL))
    }

    @Test
    fun genericAndSummaryOpenTheInboxWithoutActions() {
        show("no-preview.json")
        val n = posted("tagmail")!!
        assertNull(n.actions)
        assertEquals("/inbox", shadowOf(n.contentIntent).savedIntent.getStringExtra(MainActivity.EXTRA_URL))
        show("unlisted.json")
        assertEquals("/inbox", shadowOf(posted("inbox-summary")!!.contentIntent).savedIntent.getStringExtra(MainActivity.EXTRA_URL))
    }

    @Test
    fun suppressedThreadIsNotPosted() {
        show("three-threads.json", visible = 102)
        assertNull(posted("thread-1-102"))
        assertNotNull(posted("thread-1-103"))
    }

    @Test
    fun openingAThreadCancelsItsNotification() {
        show("three-threads.json")
        notifier.cancelThread(102)
        assertNull(posted("thread-1-102"))
        assertNotNull(posted("thread-1-101"))
        assertNotNull(posted("thread-1-103"))
    }

    @Test
    fun signInOpensTheLoginPage() {
        notifier.signIn()
        val n = posted(Notifier.SIGN_IN_TAG)!!
        assertEquals("Sign in to Tagmail", n.extras.getString(Notification.EXTRA_TITLE))
        assertEquals("/login", shadowOf(n.contentIntent).savedIntent.getStringExtra(MainActivity.EXTRA_URL))
        assertEquals(Notifier.CHANNEL_STATUS, n.channelId)
    }

    @Test
    fun nothingIsPostedWithoutThePermission() {
        shadowOf(app).denyPermissions(Manifest.permission.POST_NOTIFICATIONS)
        show("three-threads.json")
        assertTrue(shadowOf(manager).allNotifications.isEmpty())
    }

    /** AC5 through the shell hooks: the resumed app's thread is suppressed and its notification cancelled. */
    @Test
    fun hooksTrackTheVisibleThreadOnlyWhileResumed() {
        show("three-threads.json")
        val hooks = PushHooks(app)
        hooks.resumed("/thread/103")
        assertEquals(103L, Foreground.thread)
        assertNull(posted("thread-1-103"))
        hooks.pathChanged("/thread/101")
        assertEquals(101L, Foreground.thread)
        assertNull(posted("thread-1-101"))
        assertNotNull(posted("thread-1-102"))
        hooks.paused()
        assertNull(Foreground.thread)
        hooks.pathChanged("/thread/102")
        assertNull(Foreground.thread)
        assertNotNull(posted("thread-1-102"))
    }
}
