# IMAP server behaviour

What Tagmail's design depends on, measured with `cargo xtask probe-server`
(plan §4 M3). Rows marked "not yet probed" have not been run: nothing here
is guessed.

## Supported servers

Tagmail works with IMAP servers that offer TLS or STARTTLS and password
login (Gmail also with Google OAuth2), and sends through their SMTP submission service. Labels need a
server that keeps custom keywords (`PERMANENTFLAGS` with `\*`).

| Server | Status |
|--------|--------|
| Dovecot | Tested: integration tests run against it |
| Stalwart | Tested: integration tests run against it; keeps about 98 distinct labels per account (see below) |
| Gmail | Expected to work with the notes below; not yet probed |
| Fastmail | Expected to work with the notes below; not yet probed |
| Outlook.com, Microsoft 365 | Not supported |
| Others (Yahoo, iCloud, self-hosted, …) | Run the [probe](#running-the-probe) |

When a server drops a label, Tagmail shows a banner for that account:
"drops labels it doesn't know, so some labels may not stick there".

### Using Gmail

- Sign in with Google (OAuth2) or with an app password. The normal
  Google password is not supported.
  - **Sign in with Google** needs a Google Cloud OAuth client that you
    create yourself; see [Google OAuth2 setup](#google-oauth2-setup). It
    works for accounts without 2-Step Verification and for Workspace
    domains that turn off app passwords.
  - **App password** is the fallback: turn on 2-Step Verification for the
    Google account, then create an app password. It needs no setup on the
    server.
- IMAP must be enabled in Gmail's settings.
- Servers: `imap.gmail.com` port 993 with TLS, `smtp.gmail.com` port 465
  with TLS (or 587 with STARTTLS). Accounts added with Google sign-in
  always use `imap.gmail.com:993` and `smtp.gmail.com:465`, both with TLS.
- Gmail labels appear in Tagmail as folders, because that is how Gmail
  exposes them over IMAP. Tagmail's own labels are IMAP keywords, which
  the Gmail web interface does not show. Whether Gmail keeps them across
  sessions is not yet known; see [Gmail](#gmail) under the probe.
- A message with several Gmail labels is one message in Tagmail, found in
  several folders.
- Archive removes the message from INBOX and keeps it in
  `[Gmail]/All Mail`. Tagmail does not create an `Archive` folder there.
- Gmail files sent mail in Sent itself, so Tagmail does not add a copy.

#### Google OAuth2 setup

Tagmail ships no Google client id. Create one in the Google Cloud Console:

1. Create a project (or pick one). Enabling the Gmail API is not needed:
   Tagmail uses IMAP and SMTP only.
2. Configure the OAuth consent screen (Google Auth platform). Add the
   scope `https://mail.google.com/`.
3. Set the publishing status to **In production**. In **Testing**, Google
   expires refresh tokens after 7 days and you must reconnect weekly. An
   unverified app in production shows a warning screen at sign-in that you
   can click through; Google limits such apps to 100 users, which is
   enough for one owner.
4. Create credentials: **OAuth client ID**, type **Web application**. Add
   this authorized redirect URI, with the exact origin you pass to
   `--public-origin`:

   ```
   https://mail.example.com/oauth/google/callback
   ```

5. Give the server the client id and secret
   ([install.md](install.md#options)), for example:

   ```sh
   tagmail-server --data-dir /var/lib/tagmail \
     --public-origin https://mail.example.com \
     --google-client-id <id>.apps.googleusercontent.com \
     --google-client-secret-file /etc/tagmail/google-client-secret
   ```

Google sign-in needs `--public-origin` and both the client id and the
secret. Without them the **Sign in with Google** button is hidden and you
add Gmail with an app password.

Then add the account in **Settings → Accounts → Add an account**, choose **Sign in with Google**, type your Gmail address and
follow Google's consent screen. Tagmail asks for offline access and
requests `prompt=consent`, so Google issues a refresh token every time.

If Google revokes the refresh token (you removed Tagmail in your Google
account, the password changed or the token expired), the account shows
"Google access revoked; reconnect the account". Open the account in
Settings → Accounts and choose **Reconnect Google**.

An account added with Google sign-in cannot get a password later, and an
existing password account cannot be converted: add the account again.
Calendars (CalDAV) and contacts (CardDAV) are not set up for Google
accounts; see [Contacts (CardDAV)](#contacts-carddav).

### Using Fastmail

- Sign in with an app password that has IMAP and SMTP access (Fastmail
  settings, Privacy & Security).
- Servers: `imap.fastmail.com` port 993 with TLS, `smtp.fastmail.com`
  port 465 with TLS.
- Fastmail is expected to advertise `OBJECTID`, so messages would keep
  their identity across moves; neither that nor keyword persistence is
  probed yet. See [Fastmail](#fastmail) under the probe.

### Outlook.com and Microsoft 365

Not supported: Microsoft turned off password login (basic authentication)
for IMAP and SMTP, and Tagmail implements OAuth2 for Google only.

### Other providers

Most providers need an app password when two-factor authentication is on.
Before relying on labels, run the [probe](#running-the-probe) against a
test account of the provider: it shows whether custom keywords are kept,
and how many.

### Finding the server settings

When you add an account with a password, Tagmail looks up the servers
after you enter the email address and fills in the IMAP and SMTP host,
port and security. It also fills in the username the provider publishes
when the username field is empty, holds the email address, or still holds
what an earlier lookup filled in; a different username you typed stays.
You can still change every field. Once you edit any server field, later
lookups fill in nothing. If nothing is found, enter the settings by hand
as before.

The server asks, in this order, and takes the first answer with IMAP and
SMTP over TLS or STARTTLS and password login (plain-text servers are
never used):

1. `https://autoconfig.<domain>/mail/config-v1.1.xml`, which also sees
   the email address
2. `https://<domain>/.well-known/autoconfig/mail/config-v1.1.xml`
3. `https://autoconfig.thunderbird.net/v1.1/<domain>`, Mozilla's database
   of large providers (Gmail, Fastmail, GMX, …)

These are the Mozilla autoconfig files Thunderbird uses. Each request is
`https` on port 443 only, to public addresses only, without redirects,
with a 5 second timeout and at most 64 KiB. DNS SRV records (RFC 6186)
and Microsoft Autodiscover are not used.

Privacy: the third lookup sends the domain of the address (not the
address) to `autoconfig.thunderbird.net`, run by Mozilla.

Tagmail needs no DNS records of its own for this. Only if you host mail
on your own domain and want it found, publish one of:

- `autoconfig.<domain>` as an A/AAAA record (or CNAME) of an HTTPS web
  server that serves `/mail/config-v1.1.xml`, or
- `https://<domain>/.well-known/autoconfig/mail/config-v1.1.xml`.

`autoconfig.<domain>` (or `<domain>`) needs a publicly trusted HTTPS
certificate; autoconfig served over plain `http` is not used.

## Contacts (CardDAV)

Contacts live on the account's CardDAV server; Tagmail keeps a cache of
them and sends every change there. Without a CardDAV server an account has
no contacts, and recipient suggestions come from recent mail only.

Settings → Accounts → the account → Contacts discovers the server from
the mail address and the IMAP host (`/.well-known/carddav`), or from a URL
you enter. It logs in with the CardDAV login if you set one, else the
CalDAV one, else the IMAP login. When the server is under another domain
than the IMAP host, Tagmail asks before it sends your login there. New
contacts go to the account's default address book, the first one found
unless you pick another.

| Server | Status |
|--------|--------|
| Radicale | Tested: integration tests run against it |
| Stalwart | Tested: integration tests run against it |
| Hetzner webmail (Horde) | Discovery and sync tested against responses recorded from a live account (2026-12-02) |
| Fastmail, iCloud, other CardDAV servers | Expected to work; not tested |
| Google | Not supported |

### Hetzner webmail (Horde)

Hetzner's webmail (`webmail.your-server.de`) is Horde, whose address book
is served by SabreDAV under `https://webmail.your-server.de/rpc/`, with the
same login as the mailbox (the full mail address and its password).
Discovery finds it from the mail address; if it does not, enter
`https://webmail.your-server.de/rpc/` as the URL. Horde offers neither
`sync-collection` nor a CTag on address books, so every sync lists the
ETags of the address book and fetches only the cards that changed.

### Google

Google's CardDAV needs OAuth2 bearer tokens, which Tagmail's DAV client
does not send yet, and accounts added with Google sign-in have no
password to use. Contacts of a Gmail account are not available.

## Probe results

| | Dovecot 2.4.5 | Hetzner (Dovecot) | Stalwart v0.15.3 | Gmail | Fastmail |
|---|---|---|---|---|---|
| Probed | 2026-11-23, `test/compose.yml` | 2026-12-02, live account (`test/capture-hetzner.sh`) | 2026-11-23, `test/compose.yml` | not yet probed | not yet probed |
| `PERMANENTFLAGS` has `\*` | yes | not probed | yes | not yet probed | not yet probed |
| Keyword visible in the same session | yes | not probed | yes | not yet probed | not yet probed |
| Keyword persists across sessions | yes | not probed | yes | not yet probed | not yet probed |
| Distinct keywords on one message (bound: 128) | all 128 stored | not probed | 98 stored, then silently dropped (no `NO`) | not yet probed | not yet probed |
| `OBJECTID` (EMAILID) | not advertised | not advertised | advertised | not yet probed | not yet probed |
| `EMAILID` equal after `COPY` | n/a | not probed | yes | not yet probed | not yet probed |
| `RFC822.SIZE` differs after `COPY` | no (248 / 248) | not probed | no (248 / 248) | not yet probed | not yet probed |
| `COPYUID` reported | yes | not probed | yes | not yet probed | not yet probed |
| `CONDSTORE` / `QRESYNC` | yes / yes | yes / yes | yes / yes | not yet probed | not yet probed |
| `MOVE`, `UIDPLUS`, `IDLE` | yes | yes | yes | not yet probed | not yet probed |
| Special-use mailboxes | `\Junk`, `\Drafts`, `\Sent`, `\Archive`, `\Trash` | `\Trash`, `\Sent`, `\Drafts`, `\Junk` (`INBOX.spambucket`); no `\Archive` | `\Trash` ("Deleted Items"), `\Drafts`, `\Junk` ("Junk Mail"), `\Sent` ("Sent Items"); no `\Archive` | not yet probed | not yet probed |
| Sent saved by the server on SMTP submission | manual, see below | not probed | manual, see below | not yet probed | not yet probed |

Consequences for Tagmail:

- Hetzner puts every folder under the `INBOX.` namespace (delimiter `.`)
  and tags the standard ones with special-use attributes. The junk folder
  is called `INBOX.spambucket`, so Tagmail must use the `\Junk` attribute,
  not a name guess. There is no `\Archive` mailbox (like Stalwart), and
  `INBOX.Templates` carries no attribute. The recorded layout is the
  `hetzner_server()` fake in `crates/engine/src/executor_tests.rs`; the raw
  session is `crates/dav/tests/fixtures/hetzner/imap_session.txt`.

- `RFC822.SIZE` is stable across copies on both servers, so a size-including
  hash identity is stable there. The probe is how a server where it is not
  gets noticed (the plan drops the size from the hash then).
- Stalwart silently drops custom keywords past about 98 distinct ones. The
  limit holds per account, not per message: after the probe used it up, a
  new keyword on another message in another mailbox was dropped as well, and
  deleting the scratch mailboxes does not free it. A label whose keyword the
  server dropped looks stored (`STORE` answers `OK`) and is gone on the next
  `FETCH FLAGS`. Label writes must be verified by reading the flags back, and
  the probe should be run against an account you can throw away: it uses
  the keyword budget of the account it runs on.
- Stalwart has no `\Archive` mailbox, so archiving there needs a mailbox the
  user designates.
- Stalwart v0.15.3 answers `UID SEARCH HEADER <name> <value>` with an empty
  result when the mailbox holds two or more messages (one message works).
  `SEARCH SUBJECT` is unaffected. Header-search lookups (Message-ID based
  Sent and outbox matching) therefore cannot rely on it there. The IMAP
  integration test `sync_window_fetch_and_uid_search` pins the behaviour so
  that it fails the day Stalwart fixes it. When a header search comes back
  empty from a mailbox that has messages, the engine reads the Message-ID
  header of the newest 500 UIDs instead, once per op batch and mailbox or
  per Sent watch; later lookups there read only UIDs that arrived since.
  That finds appended drafts and sent copies, which land at the tail; an op that has to find older mail
  again after a UIDVALIDITY change can still miss it on Stalwart, which
  advertises OBJECTID, so this only matters for messages without one.
- The engine probes each account on its first connection after a start
  until it has a result: it sets the hidden keyword `$tagmail_probe` on the
  newest INBOX message, reads it back on another connection and clears it
  (`account.keyword_probe`: `ok`, `dropped`, `unsupported`, or `skipped`
  while INBOX is empty). A read-back that fails or finds the message gone
  gives no result, and the keyword is cleared all the same. One keyword
  cannot reveal Stalwart's limit; a label op whose keyword the server did not
  keep marks the account `labels_degraded` until a later label is kept.

Raw output of the runs above (Dovecot: `user2`; Stalwart: `user1`):

```
Dovecot 2.4.5
  PERMANENTFLAGS: \Answered \Flagged \Deleted \Seen \Draft (\* arbitrary keywords: true)
  Keyword limit: attempted 128, stored 128, error null, limit_found false
  COPY: copyuid_reported true, size_original 248, size_copy 248, size_differs false

Stalwart v0.15.3
  PERMANENTFLAGS: \Deleted \Seen \Answered \Flagged \Draft (\* arbitrary keywords: true)
  Keyword limit: attempted 128, stored 98, error null, limit_found true
  COPY: copyuid_reported true, size_differs false, email_id_equal true
```

## Running the probe

```bash
TAGMAIL_PROBE_PASSWORD=... cargo xtask probe-server \
  --host imap.example.com --port 993 --security tls --user me@example.com
```

`--security` is `tls` (implicit TLS, port 993), `starttls` (port 143) or
`plain` (local test servers only). Without `TAGMAIL_PROBE_PASSWORD` the
password is prompted for; it is never printed or logged. `--json` prints the
report as JSON instead of text.

The probe creates two scratch mailboxes named `tagmail-probe-<unix time>-a`
and `-b`, appends two tiny messages, stores keywords on them, copies one
message and deletes both mailboxes again, also when a step fails. It never
touches existing mail. A failing step is reported as `{"error": ...}` in
its own section and does not stop the others.

Against the test servers (`cargo xtask dovecot up`, `cargo xtask stalwart up`):

```bash
TAGMAIL_PROBE_PASSWORD=pass2 cargo xtask probe-server --host 127.0.0.1 --port 10143 --security plain --user user2
TAGMAIL_PROBE_PASSWORD=pass1 cargo xtask probe-server --host 127.0.0.1 --port 10145 --security plain --user user1
```

With a remote container daemon, build `xtask` for `x86_64-unknown-linux-musl`
(see `test/README.md` for the environment) and run it in the server's
network namespace: `docker create --network container:<server id>
-e TAGMAIL_PROBE_PASSWORD=... busybox /x probe-server --host 127.0.0.1
--port 31143 ...`, `docker cp` the binary to `/x`, `docker start -a`.

### Gmail

Enable IMAP in Gmail's settings. Sign-in needs an app password (account with
2-step verification) or an OAuth token; the probe sends a plain password and
does not support XOAUTH2, so use an app password:

```bash
TAGMAIL_PROBE_PASSWORD=<app password> cargo xtask probe-server \
  --host imap.gmail.com --port 993 --security tls --user you@gmail.com
```

Expect `X-GM-EXT-1` (`gmail_extensions: true`), and read the `\All` mailbox
in the special-use list. Gmail's label model makes the keyword rows
especially interesting: record whether a custom keyword stored in a scratch
folder appears as a label and survives the reconnect. Paste the human output
into the Gmail column above.

### Fastmail

Create an app password with IMAP access (Settings, Privacy & Security):

```bash
TAGMAIL_PROBE_PASSWORD=<app password> cargo xtask probe-server \
  --host imap.fastmail.com --port 993 --security tls --user you@fastmail.com
```

Fastmail advertises `OBJECTID`; check that `email_id_equal` holds after COPY.

## Not probeable over IMAP

**Sent saving.** Whether the server files a copy of a message sent through
its SMTP submission service in the Sent mailbox decides `server_saves_sent`
for the account. It cannot be probed without SMTP credentials and a real
send. Check it by hand: send one message from the account through its
submission server (port 587 or 465) without Tagmail appending anything, then
look in Sent. A copy means the server saves it (Gmail does; most others do
not).

<!-- Test coverage per server: maintained with .github/workflows/servers.yml -->
## Test coverage per server

`servers.yml` runs the same suites against each test server in
`test/compose.yml`, on pull requests touching the IMAP, engine or store
code or the server setups, on every push to `main`, and weekly to catch
drift in the server images. `TAGMAIL_IMAP_SERVER` names the server and
`TAGMAIL_IMAP_ADDR` points at it.

| Suite | Dovecot 2.4.5 | Stalwart v0.15.3 |
|---|---|---|
| IMAP (`tagmail-imap`, `tests/dovecot.rs`) | all | all |
| `probe-server`, gated on keyword persistence and COPY | `user2` | `user1` (spends its keyword budget) |
| Engine sync (`tests/dovecot.rs`) | all | all |
| Labels and ops (`tests/labels.rs`) | all | all but Gmail mode |
| Cache rebuild (`tests/rebuild.rs`) | all | all |

The 100k-message seed test (`dovecot_seed.rs`) and the Mailpit send tests
run against Dovecot only, in `e2e.yml`. The `caldav` jobs run the DAV
client suites and the engine's calendar and contacts suites
(`tests/contacts.rs`) against Radicale and Stalwart.

Where the tests expect something else on Stalwart:

- `gmail_mode_archive_only_leaves_inbox` is skipped (`skipped_on_stalwart`):
  it needs a server with a virtual `\All` mailbox, which only the
  `dovecot-gmail` variant provides.
- Stalwart names its special-use mailboxes `Sent Items`, `Deleted Items`
  and `Junk Mail`, and has no `\Archive`: the test reset creates a plain
  `Archive` folder, which the engine archives into as it would on any
  server without one.
- Without METADATA the label registry is not written to the server; the
  label test asserts that instead of reading the annotation back.
- With OBJECTID, messages appended again after their mailbox was deleted
  and recreated are new server objects with new EMAILIDs, so
  `recreated_mailbox_keeps_message_rows` expects new rows in the same
  threads there, where Dovecot keeps the old rows.
- The rebuild test finds a message's UID by reading its Message-ID header
  rather than with `UID SEARCH HEADER`, which Stalwart answers empty.
<!-- End of test coverage per server -->
