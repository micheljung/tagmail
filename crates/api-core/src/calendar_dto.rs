//! Calendar DTOs (plan §3.5). They exist in every build, so the generated
//! TypeScript types do not depend on the `calendar` feature.

use serde::{Deserialize, Deserializer, Serialize};

use crate::ops_dto::CalReplyStateDto;
use ts_rs::TS;

/// `GET /api/messages/{id}/invitation`: the invitation card and what
/// applying it would do. Reading it has no side effects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct InvitationDto {
    pub method: InvitationMethodDto,
    pub events: Vec<InvitationEventDto>,
    /// A calendar part was over the size caps and is not shown.
    pub too_large: bool,
    /// More calendar parts than are read; only the first ones are shown.
    pub truncated: bool,
    pub sender_auth: SenderAuthDto,
    /// The event as the calendar has it; `null` when not stored.
    pub stored: Option<StoredEventDto>,
    /// The invitation is older than the stored event.
    pub outdated: bool,
    /// The calendar an apply would write to; `null` when the account has
    /// none.
    pub target: Option<CalendarTargetDto>,
    /// `null` until the account's CalDAV server is known.
    pub scheduling: Option<SchedulingDto>,
    pub auto_apply: AutoApplyDto,
    /// The update (or a published event) names another ORGANIZER than the
    /// stored event: never applied without asking, and `/apply` and
    /// `/import` need `allowOrganizerChange`.
    pub organizer_changed: bool,
}

/// The iTIP `METHOD`; `none` for a calendar without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InvitationMethodDto {
    Request,
    Cancel,
    Reply,
    Publish,
    Other,
    None,
}

/// Plan §3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SenderAuthDto {
    Verified,
    /// `From` is not the organizer (or, for a reply, the attendee).
    AddressMismatch,
    Unauthenticated,
    /// No trusted authserv-id is confirmed for the account.
    UntrustedConfig,
    /// Served offline by a replica.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutoApplyDto {
    Applied,
    Pending,
    Manual,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SchedulingDto {
    Server,
    Client,
}

/// The owner's scheduling choice (plan §3.3); `auto` follows what
/// discovery detected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SchedulingOverrideDto {
    #[default]
    Auto,
    Server,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CaldavStatusDto {
    /// Not discovered yet.
    Unconfigured,
    /// The server is under another registrable domain than the IMAP
    /// host; `POST .../confirm-host` before anything is sent to it.
    NeedsConfirmation,
    Ok,
    Error,
}

/// `GET|PUT /api/accounts/{id}/caldav`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CaldavSettingsDto {
    /// `null`: discovered from the account's addresses.
    pub url: Option<String>,
    /// A login other than the IMAP one; `null` reuses the IMAP login.
    pub username: Option<String>,
    /// A password is stored for `username`; never returned itself.
    pub has_password: bool,
    /// Allows `http` URLs, like the IMAP plain-security setting.
    pub allow_insecure: bool,
    pub scheduling: SchedulingOverrideDto,
    /// What discovery detected; `null` before discovery.
    pub scheduling_detected: Option<SchedulingDto>,
    /// Invitations of an account without calendars go to this account's.
    pub fallback_account_id: Option<i64>,
    pub default_calendar_href: Option<String>,
    /// The owner-confirmed `Authentication-Results` id; `null` = never
    /// applied automatically.
    pub authserv_id: Option<String>,
    /// A proposal for `authservId`, read only.
    pub authserv_id_suggestion: Option<String>,
    pub confirmed_host: Option<String>,
    pub status: CaldavStatusDto,
    pub last_error: Option<String>,
}

/// `PUT /api/accounts/{id}/caldav` body; it replaces every setting but
/// two: `password` absent keeps the stored one for an unchanged `username`,
/// and `authservId` absent keeps the stored one (`null` clears it).
#[derive(Clone, Default, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
#[ts(optional_fields = nullable)]
pub struct CaldavSettingsInputDto {
    pub url: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    #[ts(optional = false)]
    pub allow_insecure: bool,
    #[ts(optional = false)]
    pub scheduling: SchedulingOverrideDto,
    pub fallback_account_id: Option<i64>,
    pub default_calendar_href: Option<String>,
    #[serde(deserialize_with = "present")]
    #[ts(type = "string | null", optional)]
    pub authserv_id: Option<Option<String>>,
}

impl std::fmt::Debug for CaldavSettingsInputDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaldavSettingsInputDto")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("allow_insecure", &self.allow_insecure)
            .field("scheduling", &self.scheduling)
            .finish_non_exhaustive()
    }
}

/// `POST /api/accounts/{id}/caldav/discover` and `.../confirm-host`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CaldavDiscoveryDto {
    pub status: CaldavStatusDto,
    /// The host to confirm (`needs_confirmation`) or the confirmed one.
    pub host: Option<String>,
    pub url: Option<String>,
    pub scheduling_detected: Option<SchedulingDto>,
    pub calendars: Vec<CalendarDto>,
    pub error: Option<String>,
}

/// `POST /api/accounts/{id}/caldav/confirm-host` body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmHostDto {
    pub host: String,
}

/// A calendar collection, keyed by (`accountId`, `href`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CalendarDto {
    pub account_id: i64,
    pub href: String,
    pub display_name: Option<String>,
    /// The owner's color, else the server's.
    pub color: Option<String>,
    pub visible: bool,
    pub sort: Option<i64>,
    pub writable: bool,
    /// Invitations of the account go here.
    pub is_default: bool,
}

/// `GET /api/calendars`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CalendarsDto {
    pub calendars: Vec<CalendarDto>,
}

/// `PATCH /api/calendars` body. `color: null` and `sort: null` reset to
/// the default; absent fields stay.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalendarPatchDto {
    pub account_id: i64,
    pub href: String,
    #[serde(default, deserialize_with = "present")]
    #[ts(optional)]
    pub color: Option<Option<String>>,
    #[serde(default)]
    #[ts(optional)]
    pub visible: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub default: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    #[ts(optional)]
    pub sort: Option<Option<i64>>,
}

/// Tells a field that is `null` (`Some(None)`) from one that is absent.
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PartstatDto {
    NeedsAction,
    Accepted,
    Declined,
    Tentative,
    Delegated,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CalendarTargetDto {
    pub account_id: i64,
    pub calendar_href: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct StoredEventDto {
    pub account_id: i64,
    pub calendar_href: String,
    /// The owner's PARTSTAT; `null` when not an attendee.
    pub partstat: Option<PartstatDto>,
    pub sequence: u32,
    pub status: Option<EventStatusDto>,
    /// The REPLY of my last RSVP to this event; `cancelled` is "Reply not
    /// sent" (cancelled in the outbox after the calendar was written).
    pub reply_state: Option<CalReplyStateDto>,
    /// My PARTSTAT before the RSVP whose reply was not sent.
    pub revert_partstat: Option<PartstatDto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum EventStatusDto {
    Tentative,
    Confirmed,
    Cancelled,
}

/// One VEVENT. Times are UTC RFC 3339 (`2026-11-25T09:00:00Z`); all-day
/// dates are `YYYY-MM-DD` with an exclusive end; floating times have no
/// offset (`2026-11-25T09:00:00`) and are shown as they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct InvitationEventDto {
    pub uid: String,
    /// RECURRENCE-ID of an override of one instance.
    pub recurrence_id: Option<String>,
    pub summary: Option<String>,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    /// The original TZID.
    pub tzid: Option<String>,
    pub location: Option<String>,
    /// Plain text; an HTML-only `X-ALT-DESC` is converted to text.
    pub description: Option<String>,
    pub url: Option<String>,
    pub organizer: Option<InvitationOrganizerDto>,
    pub attendees: Vec<InvitationAttendeeDto>,
    pub recurrence: Option<RecurrenceDto>,
    pub cancelled: bool,
}

/// The ORGANIZER; `email` is its calendar address, without `mailto:` for
/// a mail address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct InvitationOrganizerDto {
    pub name: Option<String>,
    pub email: String,
    /// The `EMAIL` parameter when it differs from `email`.
    pub alt_email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct InvitationAttendeeDto {
    pub name: Option<String>,
    /// The calendar address, without `mailto:` for a mail address.
    pub email: String,
    pub partstat: PartstatDto,
}

/// An RRULE with its EXDATEs; times as in [`InvitationEventDto`]. As
/// input `exdates` is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RecurrenceDto {
    pub frequency: FrequencyDto,
    pub interval: u16,
    pub count: Option<u32>,
    pub until: Option<String>,
    pub by_day: Vec<WeekdayNumDto>,
    pub by_month_day: Vec<i8>,
    pub by_month: Vec<u8>,
    #[serde(default)]
    pub exdates: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FrequencyDto {
    Secondly,
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// A BYDAY entry: `-1FR` is `{ordinal: -1, weekday: "fr"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WeekdayNumDto {
    pub ordinal: Option<i16>,
    pub weekday: WeekdayDto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WeekdayDto {
    Mo,
    Tu,
    We,
    Th,
    Fr,
    Sa,
    Su,
}

/// One instance of a cached event; times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EventInstanceDto {
    pub account_id: i64,
    pub calendar_href: String,
    pub href: String,
    pub uid: String,
    pub recurrence_id: Option<String>,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub status: Option<EventStatusDto>,
    pub partstat: Option<PartstatDto>,
    /// The times are wall clock without a zone, as for `allDay`: `start`
    /// and `end` read them as UTC.
    pub floating: bool,
}

/// `GET /api/calendar/events?from&to&calendars`: `from` and `to` are Unix
/// seconds, each `calendars` value is `<accountId>:<href>`; none lists
/// every calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEventsDto {
    pub events: Vec<EventInstanceDto>,
}

/// A cached calendar object resource with its iCalendar text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CalEventDto {
    pub account_id: i64,
    pub calendar_href: String,
    pub href: String,
    pub etag: Option<String>,
    pub uid: String,
    pub sequence: u32,
    pub status: Option<EventStatusDto>,
    pub partstat: Option<PartstatDto>,
    pub organizer: Option<String>,
    pub ics: String,
}

/// The answers an RSVP can give.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RsvpPartstatDto {
    Accepted,
    Tentative,
    Declined,
    /// Only with `sendReply: false`.
    NeedsAction,
}

/// `POST /api/calendar/rsvp`. Answers `OpDto`: `202` when queued, `200`
/// for a known `opId`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalRsvpDto {
    /// Client-generated, as for `POST /api/ops`.
    pub op_id: String,
    pub message_id: String,
    pub partstat: RsvpPartstatDto,
    /// The identity the REPLY is sent from; default: the account identity
    /// that is my ATTENDEE.
    #[serde(default)]
    #[ts(optional)]
    pub identity_id: Option<i64>,
    /// Answers an update whose ORGANIZER differs from the stored event's;
    /// without it such an RSVP answers 422.
    #[serde(default)]
    #[ts(optional)]
    pub allow_organizer_change: Option<bool>,
    /// `false` writes the answer to the calendar only, e.g. to revert to
    /// `StoredEventDto::revert_partstat`.
    #[serde(default)]
    #[ts(optional)]
    pub send_reply: Option<bool>,
}

/// `POST /api/calendar/import`: puts the events of a calendar part into a
/// calendar without sending mail. Answers `OpDto`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalImportDto {
    pub op_id: String,
    pub message_id: String,
    /// The calendar part; default: every calendar part.
    #[serde(default)]
    #[ts(optional)]
    pub part_id: Option<u32>,
    /// Default: the invitation's target calendar; both or neither.
    #[serde(default)]
    #[ts(optional)]
    pub account_id: Option<i64>,
    #[serde(default)]
    #[ts(optional)]
    pub calendar_href: Option<String>,
    /// Replaces a stored event that names another ORGANIZER; without it
    /// such an import answers 422.
    #[serde(default)]
    #[ts(optional)]
    pub allow_organizer_change: Option<bool>,
    /// Replaces the stored event of the first UID, whoever organizes it;
    /// without it an import over a stored event answers 422.
    #[serde(default)]
    #[ts(optional)]
    pub replace_existing: Option<bool>,
}

/// `POST /api/calendar/apply`: applies an updated invitation or a
/// cancellation to the stored event ("Update calendar"). Answers `OpDto`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalApplyDto {
    pub op_id: String,
    pub message_id: String,
    /// Applies an update whose ORGANIZER differs from the stored event's;
    /// without it such an update answers 422.
    #[serde(default)]
    #[ts(optional)]
    pub allow_organizer_change: Option<bool>,
}

/// `GET /api/reminders/settings`: the owner's IANA time zone, which
/// floating and all-day events start in for reminders; `null` until a
/// client set it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ReminderSettingsDto {
    pub time_zone: Option<String>,
}

/// `PATCH /api/reminders/settings` body. `ifUnset` keeps a zone the owner
/// already has: what clients send on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReminderSettingsPatchDto {
    pub time_zone: String,
    #[serde(default)]
    #[ts(optional)]
    pub if_unset: Option<bool>,
}

/// Whether `name` is an IANA time zone such as `Europe/Zurich`.
pub fn is_time_zone(name: &str) -> bool {
    #[cfg(feature = "calendar")]
    return tagmail_calendar::is_time_zone(name);
    #[cfg(not(feature = "calendar"))]
    return !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b));
}

/// A reminder reached later than this after it fired is not shown.
pub const REMINDER_GRACE_SECS: i64 = 15 * 60;

/// The payload of a `reminder` change. `upsert`: due, shown by the paired
/// `devices`; `delete`: dismissed, closed everywhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ReminderDto {
    pub alarm_key: String,
    pub account_id: i64,
    pub title: Option<String>,
    /// Unix seconds of the instance's start.
    pub start: i64,
    pub fire_at: i64,
    #[serde(default)]
    pub devices: Vec<i64>,
}

/// What the event editor shows and sets of an event's master. Times are
/// wall clock (`2026-12-01T09:00:00`, all-day `2026-12-01` with an
/// exclusive end) in `tzid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventFieldsDto {
    pub summary: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    /// `null`: floating; `UTC`; else the TZID, e.g. `Europe/Zurich`.
    pub tzid: Option<String>,
    pub attendees: Vec<EventAttendeeDto>,
    /// Minutes before the start of each reminder.
    pub alarms: Vec<i64>,
    /// The master's rule; `null`: it does not repeat. Required, so a
    /// client that does not know it cannot delete a rule by leaving it out.
    #[serde(deserialize_with = "Option::deserialize")]
    pub recurrence: Option<RecurrenceDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventAttendeeDto {
    pub email: String,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub name: Option<String>,
    /// Ignored in an edit.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub partstat: Option<PartstatDto>,
}

/// `GET /api/calendar/events/{accountId}/{href}`: one event for the editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EventDetailDto {
    pub account_id: i64,
    pub calendar_href: String,
    pub href: String,
    /// The edit's `etag`, so a change on the server is not overwritten.
    pub etag: Option<String>,
    pub uid: String,
    pub sequence: u32,
    pub organizer: Option<InvitationOrganizerDto>,
    /// No ORGANIZER, or it is one of my addresses: guests can be changed
    /// and are told about changes.
    pub organized_by_me: bool,
    /// The master repeats; an edit of an occurrence names its `scope`.
    pub recurring: bool,
    /// It repeats with exceptions (EXDATE, UNTIL, overrides), so only one
    /// occurrence can switch to or from all day.
    pub fixed_all_day: bool,
    /// The master's rule has parts `RecurrenceDto` cannot show; it is kept
    /// unless the edit sets `replaceRule`.
    pub rule_hidden: bool,
    /// The master's DTSTART in the form of `fields.start`.
    pub master_start: String,
    pub fields: EventFieldsDto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CalEditKindDto {
    Put,
    Delete,
    Move,
}

/// Which occurrences of a repeating event an edit or delete changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CalScopeDto {
    This,
    Following,
    All,
}

/// `POST /api/calendar/ops`: creates (`put` without `href`), edits,
/// deletes or moves an event. With attendees in client scheduling mode
/// the account sends the REQUEST or CANCEL. Answers `OpDto`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalEditDto {
    pub op_id: String,
    pub kind: CalEditKindDto,
    pub account_id: i64,
    pub calendar_href: String,
    /// The event's resource; absent for a new event.
    #[serde(default)]
    #[ts(optional)]
    pub href: Option<String>,
    /// `EventDetailDto::etag` the edit is based on.
    #[serde(default)]
    #[ts(optional)]
    pub etag: Option<String>,
    /// For `put`.
    #[serde(default)]
    #[ts(optional)]
    pub event: Option<EventFieldsDto>,
    /// For `move`: the calendar of the same account it goes to.
    #[serde(default)]
    #[ts(optional)]
    pub dest_calendar_href: Option<String>,
    /// For `delete` of an event someone else organizes: also decline it.
    #[serde(default)]
    #[ts(optional)]
    pub send_decline: Option<bool>,
    /// The occurrence opened, as `EventInstanceDto::recurrence_id`.
    #[serde(default)]
    #[ts(optional)]
    pub recurrence_id: Option<String>,
    /// With `recurrenceId`; `all` when absent.
    #[serde(default)]
    #[ts(optional)]
    pub scope: Option<CalScopeDto>,
    /// Confirms that a rule with parts `RecurrenceDto` cannot show
    /// (`EventDetailDto::rule_hidden`) may be replaced.
    #[serde(default)]
    #[ts(optional)]
    pub replace_rule: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_without_recurrence_is_rejected() {
        let body = |recurrence: &str| {
            format!(
                r#"{{"opId":"o","kind":"put","accountId":1,"calendarHref":"/c/","event":{{
                "summary":null,"location":null,"description":null,
                "start":"2026-12-01T09:00:00","end":"2026-12-01T10:00:00","allDay":false,
                "tzid":null,"attendees":[],"alarms":[]{recurrence}}}}}"#
            )
        };
        let err = serde_json::from_str::<CalEditDto>(&body("")).unwrap_err();
        assert!(
            err.to_string().contains("missing field `recurrence`"),
            "{err}"
        );
        let edit: CalEditDto = serde_json::from_str(&body(r#","recurrence":null"#)).unwrap();
        assert_eq!(edit.event.unwrap().recurrence, None);
        let edit: CalEditDto = serde_json::from_str(&body(
            r#","recurrence":{"frequency":"weekly","interval":1,"count":3,"until":null,
            "byDay":[{"ordinal":null,"weekday":"mo"}],"byMonthDay":[],"byMonth":[]}"#,
        ))
        .unwrap();
        assert_eq!(
            edit.event.unwrap().recurrence.unwrap().frequency,
            FrequencyDto::Weekly
        );
    }
}
