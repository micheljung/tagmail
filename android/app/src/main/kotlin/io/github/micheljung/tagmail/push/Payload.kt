package io.github.micheljung.tagmail.push

import org.json.JSONException
import org.json.JSONObject

/** One listed thread of a new-mail push (`PushPayloadDto.threads[]`). */
data class PushThread(
    val threadId: Long,
    val messageId: Long,
    val accountId: Long,
    val from: String?,
    val subject: String?,
)

/** A decrypted push, as far as the app understands it (`PushPayloadDto`, `v` 1). */
sealed interface Push {
    /** New mail. [threads] is empty without preview, on old servers, or when no entry was valid. */
    data class NewMail(val threads: List<PushThread>, val unlisted: Int) : Push

    data class Test(val url: String) : Push

    data class Reminder(val title: String?, val start: Long, val alarmTag: String, val url: String) : Push

    /** Unknown version or kind, malformed JSON, undecryptable: the generic "New mail". */
    data object Unknown : Push
}

/** Pure parser of the push plaintext; anything unexpected becomes [Push.Unknown]. */
object Payload {
    const val VERSION = 1

    fun parse(text: String?): Push {
        val json = try {
            if (text.isNullOrBlank()) return Push.Unknown
            JSONObject(text)
        } catch (_: JSONException) {
            return Push.Unknown
        }
        if (json.opt("v") != VERSION) return Push.Unknown
        return when (json.opt("kind")) {
            "newMail" -> Push.NewMail(threads(json), nonNegativeInt(json.opt("unlisted")))
            "test" -> Push.Test(safePath(json.opt("url")) ?: FALLBACK_URL)
            "reminder" -> reminder(json)
            else -> Push.Unknown
        }
    }

    private fun threads(json: JSONObject): List<PushThread> {
        val list = json.optJSONArray("threads") ?: return emptyList()
        return (0 until list.length()).mapNotNull { i ->
            val t = list.optJSONObject(i) ?: return@mapNotNull null
            val threadId = positiveId(t.opt("threadId")) ?: return@mapNotNull null
            val messageId = positiveId(t.opt("messageId")) ?: return@mapNotNull null
            val accountId = positiveId(t.opt("accountId")) ?: return@mapNotNull null
            PushThread(threadId, messageId, accountId, text(t.opt("from")), text(t.opt("subject")))
        }.distinctBy { it.accountId to it.threadId }
    }

    private fun reminder(json: JSONObject): Push {
        val r = json.optJSONObject("reminder") ?: return Push.Unknown
        val tag = text(r.opt("tag")) ?: return Push.Unknown
        val start = (r.opt("start") as? Number)?.toLong()?.takeIf { it > 0 } ?: 0L
        return Push.Reminder(text(r.opt("title")), start, tag, safePath(r.opt("url")) ?: "/calendar")
    }

    /** An integral JSON number > 0 (`org.json` gives Integer or Long; reject doubles and strings). */
    private fun positiveId(value: Any?): Long? = when (value) {
        is Int -> value.toLong()
        is Long -> value
        else -> null
    }?.takeIf { it > 0 }

    private fun nonNegativeInt(value: Any?): Int = when (value) {
        is Int -> value.coerceAtLeast(0)
        is Long -> value.coerceIn(0, Int.MAX_VALUE.toLong()).toInt()
        else -> 0
    }

    private fun text(value: Any?): String? = (value as? String)?.takeIf { it.isNotEmpty() }

    /** Only origin-relative paths (`/x`, never `//host` or a backslash). */
    fun safePath(value: Any?): String? =
        (value as? String)?.takeIf {
            it.startsWith("/") && !it.startsWith("//") && it.none { c -> c == '\\' || c.isWhitespace() || c.isISOControl() }
        }

    const val FALLBACK_URL = "/inbox"
}
