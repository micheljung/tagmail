package io.github.micheljung.tagmail.push

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** AC8 over the golden fixtures, AC5 suppression. Robolectric only for the real `org.json`. */
@RunWith(RobolectricTestRunner::class)
class NotificationRulesTest {
    /** tag, title, body, url, alert, has actions */
    private fun specs(name: String, visible: Long? = null) =
        NotificationRules.specs(Payload.parse(fixture(name)), visible)
            .map { listOf(it.tag, it.title, it.body, it.url, it.alert, it.thread != null) }

    private val generic = listOf("tagmail", "New mail", "", "/inbox", true, false)

    @Test
    fun threeThreadsGiveThreeNotificationsOnlyTheNewestAlerts() {
        assertEquals(
            listOf(
                listOf("thread-1-103", "Carol", "Re: Plans", "/thread/103", true, true),
                listOf("thread-1-102", "Bob", "Invoice", "/thread/102", false, true),
                listOf("thread-1-101", "Alice", "Lunch?", "/thread/101", false, true),
            ),
            specs("three-threads.json"),
        )
    }

    @Test
    fun unlistedAddsOneSilentSummaryWithoutActions() {
        assertEquals(
            listOf(
                listOf("thread-1-204", "Sender4", "Update", "/thread/204", true, true),
                listOf("thread-1-203", "Sender3", "Update", "/thread/203", false, true),
                listOf("thread-1-202", "Sender2", "Update", "/thread/202", false, true),
                listOf("thread-1-201", "Sender1", "Update", "/thread/201", false, true),
                listOf("inbox-summary", "3 more conversations", "", "/inbox", false, false),
            ),
            specs("unlisted.json"),
        )
    }

    @Test
    fun withoutThreadsItIsTheGenericNewMail() {
        assertEquals(listOf(generic), specs("no-preview.json"))
        assertEquals(listOf(generic), specs("old-v1-single.json"))
        assertEquals(listOf(generic), NotificationRules.specs(Payload.parse("garbage"), null).map {
            listOf(it.tag, it.title, it.body, it.url, it.alert, it.thread != null)
        })
        assertEquals(listOf(generic), NotificationRules.specs(Push.Unknown, 5).map {
            listOf(it.tag, it.title, it.body, it.url, it.alert, it.thread != null)
        })
    }

    @Test
    fun testAndReminderHaveNoActions() {
        assertEquals(listOf(listOf("tagmail", "Test notification", "", "/settings/notifications", true, false)), specs("test.json"))
        val reminder = NotificationRules.specs(Payload.parse(fixture("reminder.json")), null).single()
        assertEquals(listOf("alarm-1", "Dentist", "/calendar", null), listOf(reminder.tag, reminder.title, reminder.url, reminder.thread))
        assertTrue(reminder.body, reminder.body.startsWith("Starts "))
    }

    @Test
    fun visibleThreadIsSuppressedAndTheNextOneAlerts() {
        assertEquals(
            listOf(
                listOf("thread-1-102", "Bob", "Invoice", "/thread/102", true, true),
                listOf("thread-1-101", "Alice", "Lunch?", "/thread/101", false, true),
            ),
            specs("three-threads.json", visible = 103),
        )
        assertEquals(listOf("thread-1-103", "thread-1-101"), specs("three-threads.json", visible = 102).map { it[0] })
        assertEquals(3, specs("three-threads.json", visible = 999).size)
    }

    @Test
    fun onlyThreadSuppressedMeansNothingOrAnAlertingSummary() {
        val one = Push.NewMail(listOf(PushThread(7, 70, 1, "A", "S")), 0)
        assertEquals(emptyList<NotificationSpec>(), NotificationRules.specs(one, 7))
        val withSummary = NotificationRules.specs(one.copy(unlisted = 1), 7).single()
        assertEquals(listOf("inbox-summary", "1 more conversation", true), listOf(withSummary.tag, withSummary.title, withSummary.alert))
    }

    @Test
    fun threadOfPath() {
        assertEquals(42L, NotificationRules.threadOf("/thread/42"))
        assertEquals(42L, NotificationRules.threadOf("/thread/42/"))
        assertNull(NotificationRules.threadOf("/thread/0"))
        assertNull(NotificationRules.threadOf("/thread/abc"))
        assertNull(NotificationRules.threadOf("/inbox"))
        assertNull(NotificationRules.threadOf("/x/thread/42"))
        assertNull(NotificationRules.threadOf(null))
    }
}
