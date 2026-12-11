package io.github.micheljung.tagmail

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class LinksTest {
    private val origin = "https://mail.example.ch"

    private fun check(expected: Link, url: String) = assertEquals(url, expected, Links.classify(url, origin))

    @Test
    fun sameOriginStaysInApp() {
        check(Link.InApp, "https://mail.example.ch/")
        check(Link.InApp, "https://mail.example.ch/thread/42?x=1#y")
        check(Link.InApp, "https://MAIL.example.ch/inbox")
        check(Link.InApp, "https://mail.example.ch:443/inbox")
    }

    @Test
    fun portMismatchIsExternal() {
        check(Link.External, "https://mail.example.ch:8443/inbox")
        assertEquals(Link.InApp, Links.classify("https://mail.example.ch:8443/x", "https://mail.example.ch:8443"))
        assertEquals(Link.External, Links.classify("https://mail.example.ch/x", "https://mail.example.ch:8443"))
    }

    @Test
    fun httpDowngradeNeverLoadsInApp() {
        check(Link.External, "http://mail.example.ch/inbox")
        check(Link.External, "http://mail.example.ch:443/inbox")
    }

    @Test
    fun otherHostsAreExternal() {
        check(Link.External, "https://example.org/a")
        check(Link.External, "https://mail.example.ch.evil.org/")
        check(Link.External, "https://evil.org/@mail.example.ch")
        check(Link.External, "https://user@mail.example.ch/")
    }

    @Test
    fun dangerousSchemesAreBlocked() {
        check(Link.Blocked, "intent://scan/#Intent;scheme=zxing;package=x;end")
        check(Link.Blocked, "javascript:alert(1)")
        check(Link.Blocked, "file:///sdcard/x")
        check(Link.Blocked, "content://x/y")
        check(Link.Blocked, "data:text/html,hi")
        check(Link.Blocked, "not a url")
        check(Link.Blocked, "https:///nohost")
    }

    @Test
    fun mailtoOpensComposeWithEncodedFields() {
        val mailto = "mailto:a@b.ch?cc=c@d.ch&subject=Hi%20there&body=x+y"
        check(Link.Mailto, mailto)
        check(Link.Mailto, "MAILTO:a@b.ch")
        assertEquals(
            "https://mail.example.ch/inbox?mailto=mailto%3Aa%40b.ch%3Fcc%3Dc%40d.ch%26subject%3DHi%2520there%26body%3Dx%2By",
            Links.mailtoUrl(origin, mailto),
        )
        assertEquals("https://mail.example.ch/inbox?mailto=mailto%3Aa%20b%40c.ch", Links.mailtoUrl("$origin/", "mailto:a b@c.ch"))
    }

    @Test
    fun notificationPathsMustStayInApp() {
        assertEquals("https://mail.example.ch/thread/42", Links.inAppUrl(origin, "/thread/42"))
        assertNull(Links.inAppUrl(origin, "//evil.org/x"))
        assertNull(Links.inAppUrl(origin, "https://evil.org"))
        assertNull(Links.inAppUrl(origin, "@evil.org"))
        assertNull(Links.inAppUrl(origin, "/\\evil.org"))
        assertNull(Links.inAppUrl(origin, null))
    }

    @Test
    fun inAppPathOnlyForOrigin() {
        assertEquals("/thread/7", Links.inAppPath("https://mail.example.ch/thread/7?q=secret", origin))
        assertEquals("/", Links.inAppPath("https://mail.example.ch", origin))
        assertNull(Links.inAppPath("https://evil.org/thread/7", origin))
        assertNull(Links.inAppPath(null, origin))
    }
}
