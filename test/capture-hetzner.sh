#!/usr/bin/env bash
# Records Hetzner (Horde/SabreDAV + Dovecot) responses as test fixtures.
# Run it yourself against a throwaway mailbox; nothing is sent anywhere but
# to your Hetzner hosts. Output: ./hetzner-capture/ and hetzner-capture.tgz,
# with your address and password replaced. Skim the files before sharing.
set -euo pipefail

read -rp "Mailbox address: " USER_ADDR
read -rsp "Password (not echoed, not written to disk): " PASS; echo
read -rp "DAV base URL [https://webmail.your-server.de/rpc/]: " DAV
DAV="${DAV:-https://webmail.your-server.de/rpc/}"
read -rp "IMAP host [mail.your-server.de]: " IMAP
IMAP="${IMAP:-mail.your-server.de}"

OUT=hetzner-capture
rm -rf "$OUT"; mkdir -p "$OUT/dav" "$OUT/imap"

redact() {
  # Mailbox address and domain become example.com; password dropped if echoed.
  local domain="${USER_ADDR#*@}"
  sed -e "s/$(printf '%s' "$USER_ADDR" | sed 's/[.[\*^$/]/\\&/g')/user@example.com/g" \
      -e "s/$(printf '%s' "$domain" | sed 's/[.[\*^$/]/\\&/g')/example.com/g" \
      -e "s/$(printf '%s' "$PASS" | sed 's/[.[\*^$/]/\\&/g')/REDACTED/g"
}

# Credentials go through a curl config on a pipe, not argv.
dav() { # name method url depth body
  local name=$1 method=$2 url=$3 depth=$4 body=${5:-}
  local args=(-sS -o - -w '\n<!-- HTTP %{http_code} -->\n' -X "$method" -H "Depth: $depth"
              -H 'Content-Type: application/xml; charset=utf-8')
  [ -n "$body" ] && args+=(--data "$body")
  curl "${args[@]}" -K <(printf 'user = "%s:%s"\n' "$USER_ADDR" "$PASS") "$url" \
    2>&1 | redact > "$OUT/dav/$name.xml" || true
  echo "  dav/$name.xml"
}

echo "DAV:"
# Unauthenticated: no credentials, so a plain curl.
curl -sS -X PROPFIND -H 'Depth: 0' -w '\n<!-- HTTP %{http_code} -->\n' "$DAV" \
  2>&1 | redact > "$OUT/dav/unauthenticated.xml" || true
echo "  dav/unauthenticated.xml"

dav well_known PROPFIND "${DAV%/rpc/}/.well-known/carddav" 0
dav root_principal PROPFIND "$DAV" 0 '<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>'
dav principal PROPFIND "${DAV}principals/$USER_ADDR/" 0 '<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:prop><c:calendar-home-set/><card:addressbook-home-set/><c:schedule-outbox-URL/><c:schedule-inbox-URL/></d:prop></d:propfind>'
dav home_depth1 PROPFIND "${DAV}calendars/$USER_ADDR/" 1 '<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:displayname/><d:getctag/><d:sync-token/></d:prop></d:propfind>'
dav addressbooks_depth1 PROPFIND "${DAV}addressbooks/$USER_ADDR/" 1 '<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:displayname/><d:getctag/><d:sync-token/></d:prop></d:propfind>'
dav etags_depth1 PROPFIND "${DAV}addressbooks/$USER_ADDR/default/" 1 '<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:getetag/><d:getcontenttype/></d:prop></d:propfind>'
echo "  (multiget needs real hrefs: copy two <d:href> values from etags_depth1.xml into MULTIGET_HREFS to record it)"
if [ -n "${MULTIGET_HREFS:-}" ]; then
  hrefs=""; for h in $MULTIGET_HREFS; do hrefs+="<d:href>$h</d:href>"; done
  dav multiget REPORT "${DAV}addressbooks/$USER_ADDR/default/" 1 "<?xml version=\"1.0\"?><card:addressbook-multiget xmlns:d=\"DAV:\" xmlns:card=\"urn:ietf:params:xml:ns:carddav\"><d:prop><d:getetag/><card:address-data/></d:prop>$hrefs</card:addressbook-multiget>"
fi

echo "IMAP:"
{
  sleep 2
  printf 'a1 CAPABILITY\r\n'; sleep 1
  printf 'a2 LOGIN "%s" "%s"\r\n' "$USER_ADDR" "$PASS"; sleep 2
  printf 'a3 CAPABILITY\r\n'; sleep 1
  printf 'a4 NAMESPACE\r\n'; sleep 1
  printf 'a5 LIST "" "*"\r\n'; sleep 1
  printf 'a6 LIST (SPECIAL-USE) "" "*"\r\n'; sleep 1
  printf 'a7 LOGOUT\r\n'; sleep 1
} | openssl s_client -connect "$IMAP:993" -quiet 2>/dev/null \
  | grep -v '^a2 LOGIN' | redact > "$OUT/imap/session.txt" || true
echo "  imap/session.txt"

# Last line of defence: refuse to package anything still containing the password.
if grep -rqF -- "$PASS" "$OUT"; then echo "Password found in output; not packaging." >&2; exit 1; fi
tar czf hetzner-capture.tgz "$OUT"
echo
echo "Done. Review $OUT/, then send hetzner-capture.tgz (or paste the files)."
