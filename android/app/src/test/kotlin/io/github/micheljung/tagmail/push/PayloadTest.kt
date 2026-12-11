package io.github.micheljung.tagmail.push

import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

/** Robolectric only for the real `org.json`. */
@RunWith(RobolectricTestRunner::class)
class PayloadTest {
    @Test
    fun threeThreadsFixture() {
        assertEquals(
            Push.NewMail(
                listOf(
                    PushThread(103, 3003, 1, "Carol", "Re: Plans"),
                    PushThread(102, 2002, 1, "Bob", "Invoice"),
                    PushThread(101, 1001, 1, "Alice", "Lunch?"),
                ),
                unlisted = 0,
            ),
            Payload.parse(fixture("three-threads.json")),
        )
    }

    @Test
    fun unlistedFixture() {
        val push = Payload.parse(fixture("unlisted.json")) as Push.NewMail
        assertEquals(listOf(204L, 203L, 202L, 201L), push.threads.map { it.threadId })
        assertEquals(listOf("Sender4", "Sender3", "Sender2", "Sender1"), push.threads.map { it.from })
        assertEquals(3, push.unlisted)
    }

    @Test
    fun noPreviewAndOldSingleCarryNoThreads() {
        assertEquals(Push.NewMail(emptyList(), 0), Payload.parse(fixture("no-preview.json")))
        assertEquals(Push.NewMail(emptyList(), 0), Payload.parse(fixture("old-v1-single.json")))
    }

    @Test
    fun testAndReminderFixtures() {
        assertEquals(Push.Test("/settings/notifications"), Payload.parse(fixture("test.json")))
        assertEquals(Push.Reminder("Dentist", 1_800_000_000, "alarm-1", "/calendar"), Payload.parse(fixture("reminder.json")))
    }

    @Test
    fun unknownVersionKindAndMalformedJsonAreGeneric() {
        for (text in listOf(
            null, "", "not json", "[]", "{}", """{"v":2,"kind":"newMail","url":"/inbox"}""",
            """{"v":"1","kind":"newMail"}""", """{"v":1.5,"kind":"newMail"}""", """{"v":1,"kind":"other","url":"/"}""",
            """{"v":1,"kind":"reminder","url":"/","reminder":{"title":"x"}}""",
        )) {
            assertEquals(text.toString(), Push.Unknown, Payload.parse(text))
        }
    }

    @Test
    fun invalidThreadEntriesAreSkipped() {
        val push = Payload.parse(
            """{"v":1,"kind":"newMail","url":"/inbox","unlisted":-4,"threads":[
                {"threadId":0,"messageId":1,"accountId":1},
                {"threadId":-5,"messageId":1,"accountId":1},
                {"messageId":1,"accountId":1},
                {"threadId":"7","messageId":1,"accountId":1},
                {"threadId":7.5,"messageId":1,"accountId":1},
                {"threadId":8,"messageId":1,"accountId":0},
                {"threadId":9,"accountId":1},
                "x", null, 3,
                {"threadId":9007199254740993,"messageId":2,"accountId":2,"from":"","subject":5},
                {"threadId":9007199254740993,"messageId":3,"accountId":2,"from":"dup"}
            ]}""",
        )
        assertEquals(Push.NewMail(listOf(PushThread(9007199254740993, 2, 2, null, null)), 0), push)
    }

    @Test
    fun allEntriesInvalidMeansNoThreads() {
        assertEquals(
            Push.NewMail(emptyList(), 2),
            Payload.parse("""{"v":1,"kind":"newMail","url":"/inbox","unlisted":2,"threads":[{"threadId":-1}]}"""),
        )
    }

    @Test
    fun foreignTestUrlFallsBackToInbox() {
        assertEquals(Push.Test("/inbox"), Payload.parse("""{"v":1,"kind":"test","url":"//evil.org/x"}"""))
        assertEquals(Push.Test("/inbox"), Payload.parse("""{"v":1,"kind":"test","url":"https://evil.org"}"""))
        assertEquals(Push.Test("/inbox"), Payload.parse("""{"v":1,"kind":"test","url":"/\\evil.org"}"""))
    }
}
