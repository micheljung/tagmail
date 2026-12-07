//! Events the owner creates, edits, deletes or moves (plan §4 M-F):
//! `POST /api/calendar/ops` becomes a `put`, `delete` or `move` op on the
//! cached copy. With attendees and client scheduling (§3.3) the account
//! that organizes the event sends the REQUEST or CANCEL through the
//! outbox, under `<opId>#request` and `<opId>#cancel`. An occurrence of a
//! series is edited alone, from there on (a split, whose new series is the
//! op `<opId>#following`), or with all of them (§4 M-G).

use tagmail_api_core::calendar_dto::{CalEditDto, CalEditKindDto, CalScopeDto};
use tagmail_api_core::compose::{ComposeError, ComposeResult};
use tagmail_api_core::compose_dto::IdentityDto;
use tagmail_api_core::dto::AddressDto;
use tagmail_api_core::{Submitted, WriteError, WriteResult, event_fields};
use tagmail_calendar::{
    EditOrganizer, EventFields, EventTime, Frequency, LocalTime, MAX_COUNT, Method, Recurrence,
};
use tagmail_core::AccountId;
use tagmail_store::calendar::{self, Scheduling};
use tagmail_store::rusqlite::{OptionalExtension, params};
use time::{OffsetDateTime, PrimitiveDateTime};

use super::executor::{self, CalOp, CalOpKind, FOLLOWING_SUFFIX};
use super::invite::record;
use crate::compose::{self, GeneratedMessage};
use crate::identities::identities;
use crate::outgoing::Words;
use crate::supervisor::{ConnectorFactory, Engine, Stores};

pub(crate) const REQUEST_SUFFIX: &str = "#request";
pub(crate) const CANCEL_SUFFIX: &str = "#cancel";
const UID_BYTES: usize = 16;
const UID_DOMAIN: &str = "tagmail";

/// The cached copy an edit starts from.
struct Stored {
    etag: Option<String>,
    uid: String,
    ics: Vec<u8>,
}

fn new_uid() -> String {
    let mut random = [0u8; UID_BYTES];
    getrandom::fill(&mut random).expect("the OS random source is available");
    let hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}@{UID_DOMAIN}")
}

fn invalid(field: &str, message: impl Into<String>) -> WriteError {
    WriteError::invalid(field, message)
}

/// The most times a changed rule may skip between occurrences.
const MAX_INTERVAL: u16 = 999;
/// The most weeks a monthly or yearly BYDAY ordinal counts.
const MAX_ORDINAL: i16 = 5;
/// The most days a BYMONTHDAY counts.
const MAX_MONTH_DAY: u8 = 31;

/// Whether `until` ends before `start`. A UTC `until` of a zoned start
/// is compared by date with a day of slack, as the zone may differ.
fn ends_before(until: &EventTime, start: &LocalTime) -> bool {
    let (wall, zone) = match start {
        LocalTime::Date(d) => (d.midnight(), None),
        LocalTime::DateTime { local, zone } => (*local, zone.as_deref()),
    };
    let at = PrimitiveDateTime::new(until.instant.date(), until.instant.time());
    if until.all_day {
        at.date() < wall.date()
    } else if until.floating || zone == Some("UTC") || start.is_date() {
        at < wall
    } else {
        at.date().next_day().is_some_and(|d| d < wall.date())
    }
}

/// The checks a rule the editor changed must pass; a stored rule sent
/// back unchanged is never checked.
fn check_rule(rule: &Recurrence, start: &LocalTime) -> Result<(), WriteError> {
    let bad = |why: String| Err(invalid("recurrence", why));
    let ordinals = match rule.frequency {
        Frequency::Daily | Frequency::Weekly => false,
        Frequency::Monthly | Frequency::Yearly => true,
        _ => return bad("repeat daily, weekly, monthly or yearly".to_owned()),
    };
    if !(1..=MAX_INTERVAL).contains(&rule.interval) {
        return bad(format!("repeat every 1 to {MAX_INTERVAL}"));
    }
    if rule
        .count
        .is_some_and(|c| c == 0 || usize::try_from(c).map_or(true, |c| c > MAX_COUNT))
    {
        return bad(format!("end after 1 to {MAX_COUNT} occurrences"));
    }
    if rule.count.is_some() && rule.until.is_some() {
        return bad("end on a date or after a number of occurrences, not both".to_owned());
    }
    if rule.until.as_ref().is_some_and(|u| ends_before(u, start)) {
        return bad("the end date is before the start".to_owned());
    }
    if rule
        .by_month_day
        .iter()
        .any(|d| *d == 0 || d.unsigned_abs() > MAX_MONTH_DAY)
    {
        return bad(format!("days of the month are 1 to {MAX_MONTH_DAY}"));
    }
    if rule.by_day.iter().any(|d| {
        d.ordinal
            .is_some_and(|o| !ordinals || o == 0 || o.abs() > MAX_ORDINAL)
    }) {
        return bad(format!(
            "a weekday of the month is its 1st to {MAX_ORDINAL}th or last ones"
        ));
    }
    Ok(())
}

fn unreadable(e: impl ToString) -> WriteError {
    invalid("event", e.to_string())
}

fn compose_error(e: ComposeError) -> WriteError {
    match e {
        ComposeError::Invalid { field, message } => WriteError::invalid(field, message),
        other => WriteError::internal(other.to_string()),
    }
}

/// What an iTIP message says about the event: its title and description.
#[derive(Clone, Copy)]
struct Titled<'a> {
    summary: Option<&'a str>,
    description: Option<&'a str>,
}

/// An iTIP message of `method` from `identity` to `to`, as the outbox
/// sends it.
async fn itip(
    stores: &Stores,
    op_id: String,
    identity: &IdentityDto,
    to: Vec<AddressDto>,
    event: Titled<'_>,
    ics: String,
    method: Method,
) -> ComposeResult<GeneratedMessage> {
    let title = event.summary.unwrap_or("(no title)");
    let subject = match method {
        Method::Cancel => format!("Cancelled: {title}"),
        _ => title.to_owned(),
    };
    let text = event
        .description
        .filter(|d| !d.trim().is_empty())
        .unwrap_or("");
    let build = |from: &AddressDto, msgid: &str, date: i64| {
        crate::outgoing::itip_mime(
            from,
            &to,
            Words {
                subject: &subject,
                text,
            },
            msgid,
            date,
            &ics,
            &method,
        )
    };
    compose::write_generated(
        stores,
        op_id,
        identity.account_id,
        Some(identity.id),
        &to,
        subject.clone(),
        &build,
    )
    .await
}

fn recipients(addresses: &[String], organizer: &str) -> Vec<AddressDto> {
    addresses
        .iter()
        .filter(|a| !a.eq_ignore_ascii_case(organizer))
        .map(|a| AddressDto {
            name: None,
            email: a.clone(),
        })
        .collect()
}

/// A REQUEST or CANCEL to send: the outbox op id suffix, the attendees,
/// the iCalendar object and its method.
type Message = (String, Vec<String>, String, Method);

impl<F: ConnectorFactory> Engine<F> {
    /// The outbox messages of `op_id` from the organizer `sender` to each
    /// message's attendees but the organizer.
    async fn send(
        &self,
        op_id: &str,
        sender: Option<&IdentityDto>,
        event: Titled<'_>,
        messages: Vec<Message>,
        no_sender: &(dyn Fn() -> WriteError + Sync),
    ) -> WriteResult<Vec<GeneratedMessage>> {
        let mut generated = Vec::new();
        for (suffix, to, ics, method) in messages {
            let Some(identity) = sender else {
                if to.is_empty() {
                    continue;
                }
                return Err(no_sender());
            };
            let to = recipients(&to, &identity.address);
            if to.is_empty() {
                continue;
            }
            generated.push(
                itip(
                    &self.inner.stores,
                    format!("{op_id}{suffix}"),
                    identity,
                    to,
                    event,
                    ics,
                    method,
                )
                .await
                .map_err(compose_error)?,
            );
        }
        Ok(generated)
    }

    /// `POST /api/calendar/ops`.
    pub(crate) async fn submit_edit(&self, dto: CalEditDto) -> WriteResult<Submitted> {
        if let Some(existing) = self.existing_cal(&dto.op_id).await? {
            return Ok(existing);
        }
        let stores = self.inner.stores.clone();
        let account = AccountId(dto.account_id);
        let (config, mine, addresses) = stores
            .config
            .read(move |c| {
                let config = calendar::load_caldav(c, account)?.unwrap_or_default();
                Ok((config, identities(c), calendar::my_addresses(c, account)?))
            })
            .await
            .map_err(WriteError::internal)?;
        let mine: Vec<IdentityDto> = mine
            .map_err(compose_error)?
            .into_iter()
            .filter(|i| i.account_id == account.0)
            .collect();
        let (calendar_href, href, dest) = (
            dto.calendar_href.clone(),
            dto.href.clone(),
            dto.dest_calendar_href.clone(),
        );
        let (known, dest_known, stored) = stores
            .cache
            .read(move |c| {
                let calendars = calendar::calendars(c, Some(account))?;
                let has = |h: &str| calendars.iter().any(|r| r.href == h && r.writable);
                let stored = match &href {
                    Some(href) => {
                        let row: Option<(i64, Option<String>, String)> = c
                            .query_row(
                                "SELECT e.id, e.etag, e.uid FROM cal_event e \
                                 JOIN calendar k ON k.id = e.calendar_id \
                                 WHERE k.account_id = ?1 AND k.href = ?2 AND e.href = ?3",
                                params![account.0, calendar_href, href],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                            )
                            .optional()?;
                        match row {
                            Some((id, etag, uid)) => Some(Stored {
                                etag,
                                uid,
                                ics: calendar::event_ics(c, id)?.unwrap_or_default(),
                            }),
                            None => None,
                        }
                    }
                    None => None,
                };
                Ok((
                    has(&calendar_href),
                    dest.as_deref().is_some_and(has),
                    stored,
                ))
            })
            .await
            .map_err(WriteError::internal)?;
        if !known {
            return Err(invalid("calendarHref", "no such writable calendar"));
        }
        if dto.href.is_some() && stored.is_none() {
            return Err(WriteError::NotFound("no such event".to_owned()));
        }
        if let (Some(s), Some(etag)) = (&stored, &dto.etag)
            && s.etag.as_ref() != Some(etag)
        {
            return Err(WriteError::Conflict(
                "the event changed since it was opened; open it again".to_owned(),
            ));
        }
        let before = stored
            .as_ref()
            .and_then(|s| tagmail_calendar::parse(&s.ics).ok());
        let main = before.as_ref().and_then(|c| {
            c.events
                .iter()
                .find(|e| e.recurrence_id.is_none())
                .or_else(|| c.events.first())
                .cloned()
        });
        let organizer = main
            .as_ref()
            .and_then(|e| e.organizer.as_ref())
            .map(|o| o.address.clone());
        let organized = event_fields::organized_by(organizer.as_deref(), &addresses);
        let default = mine.iter().find(|i| i.is_default).or(mine.first());
        let sender = match &organizer {
            _ if !organized => None,
            Some(o) => mine.iter().find(|i| i.address.eq_ignore_ascii_case(o)),
            None => default,
        };
        let no_sender = || {
            invalid(
                "attendees",
                match &organizer {
                    Some(o) => format!("add an identity for {o} to update guests"),
                    None => "add an identity to invite guests".to_owned(),
                },
            )
        };
        let client = config.scheduling() != Some(Scheduling::Server);
        let schedules = client && organized;

        let occurrence = match (&dto.recurrence_id, dto.scope) {
            (None, None | Some(CalScopeDto::All)) => None,
            (None, Some(_)) => return Err(invalid("recurrenceId", "name the occurrence")),
            (Some(rid), scope) => {
                let Some(calendar) = before
                    .as_ref()
                    .filter(|c| tagmail_calendar::fields_at(c, rid).is_some())
                else {
                    return Err(invalid("recurrenceId", "no such occurrence"));
                };
                Some(match scope.unwrap_or(CalScopeDto::All) {
                    CalScopeDto::Following if tagmail_calendar::starts_series(calendar, rid) => {
                        (rid.clone(), CalScopeDto::All)
                    }
                    scope => (rid.clone(), scope),
                })
            }
        };
        let uid = stored.as_ref().map_or_else(new_uid, |s| s.uid.clone());
        let mut op = CalOp::new(
            dto.op_id.clone(),
            account,
            match dto.kind {
                CalEditKindDto::Put => CalOpKind::Put,
                CalEditKindDto::Delete => CalOpKind::Delete,
                CalEditKindDto::Move => CalOpKind::Move,
            },
            uid.clone(),
        );
        op.calendar_href = Some(dto.calendar_href.clone());
        op.href = dto.href.clone();
        op.if_match = match dto.kind {
            CalEditKindDto::Move => dto.etag.clone(),
            _ => stored.as_ref().and_then(|s| s.etag.clone()),
        };
        let now = OffsetDateTime::now_utc();
        let mut ics = None;
        let mut reply = None;
        let mut generated = Vec::new();
        let mut following = None;
        match dto.kind {
            CalEditKindDto::Put => {
                let wanted = dto
                    .event
                    .as_ref()
                    .ok_or_else(|| invalid("event", "a put needs the event"))?;
                let held_zone = main.as_ref().and_then(|e| e.start.tzid.clone());
                let fields = event_fields::fields_of(wanted, |z| {
                    held_zone.as_deref() == Some(z) || tagmail_calendar::is_known_zone(z)
                })
                .map_err(|(field, why)| invalid(field, why))?;
                let held_master = before.as_ref().and_then(tagmail_calendar::fields);
                let rule_changed = !tagmail_calendar::rule_eq(
                    fields.recurrence.as_ref(),
                    held_master.as_ref().and_then(|h| h.recurrence.as_ref()),
                );
                if rule_changed {
                    if matches!(&occurrence, Some((_, CalScopeDto::This))) {
                        return Err(invalid(
                            "recurrence",
                            "one occurrence cannot repeat; change this and following or all",
                        ));
                    }
                    if dto.replace_rule != Some(true)
                        && before.as_ref().is_some_and(tagmail_calendar::rule_hidden)
                    {
                        return Err(invalid(
                            "recurrence",
                            "this rule has parts the editor cannot show; confirm replacing it",
                        ));
                    }
                    if let Some(rule) = &fields.recurrence {
                        check_rule(rule, &fields.start)?;
                    }
                }
                let held = before.as_ref().and_then(|c| match &occurrence {
                    Some((rid, _)) => tagmail_calendar::fields_at(c, rid),
                    None => tagmail_calendar::fields(c),
                });
                let held_guests: Vec<String> = held
                    .iter()
                    .flat_map(|f| &f.attendees)
                    .map(|a| a.address.to_ascii_lowercase())
                    .collect();
                let guests: Vec<String> = fields
                    .attendees
                    .iter()
                    .map(|a| a.address.to_ascii_lowercase())
                    .collect();
                let same_guests = guests.len() == held_guests.len()
                    && guests.iter().all(|g| held_guests.contains(g));
                if !organized && !same_guests {
                    return Err(invalid(
                        "attendees",
                        "the organizer decides who is invited to this event",
                    ));
                }
                if organized && sender.is_none() && guests.iter().any(|g| !held_guests.contains(g))
                {
                    return Err(no_sender());
                }
                let series_fields = match &occurrence {
                    Some((_, CalScopeDto::This)) => None,
                    Some((rid, _)) => Some(
                        before
                            .as_ref()
                            .and_then(|c| tagmail_calendar::rebase(c, rid, &fields))
                            .ok_or_else(|| invalid("recurrenceId", "no such occurrence"))?,
                    ),
                    None => Some(fields.clone()),
                };
                let toggled = match (&held_master, &series_fields) {
                    (Some(h), Some(f)) => {
                        h.start.is_date() != f.start.is_date() || h.start.zone() != f.start.zone()
                    }
                    _ => false,
                };
                if !organized && matches!(&occurrence, Some((_, CalScopeDto::Following))) {
                    return Err(invalid(
                        "scope",
                        "only the organizer can split this series; change this occurrence or all of them",
                    ));
                }
                if toggled
                    && before.as_ref().is_some_and(|c| {
                        tagmail_calendar::has_until(c) || tagmail_calendar::has_exceptions(c)
                    })
                {
                    return Err(invalid(
                        "allDay",
                        "this repeating event has exceptions or an end date; only one occurrence can switch to or from all day or another time zone",
                    ));
                }
                let new_organizer = sender.map(|i| EditOrganizer {
                    address: i.address.clone(),
                    name: i.name.clone(),
                });
                let adds_organizer = new_organizer.as_ref().filter(|_| organizer.is_none());
                let agent = organized.then_some(client && !fields.attendees.is_empty());
                let stored_ics = stored.as_ref().map(|s| s.ics.as_slice());
                let master_guests: Vec<String> = before
                    .as_ref()
                    .and_then(tagmail_calendar::fields)
                    .iter()
                    .flat_map(|f| &f.attendees)
                    .map(|a| a.address.clone())
                    .collect();
                let attendees: Vec<String> =
                    fields.attendees.iter().map(|a| a.address.clone()).collect();
                let mut messages: Vec<Message> = Vec::new();
                let edited = match (&occurrence, stored_ics) {
                    (Some((rid, CalScopeDto::This)), Some(ics)) => {
                        let edited = tagmail_calendar::edit_this(
                            ics,
                            rid,
                            &fields,
                            adds_organizer,
                            agent,
                            organized,
                            now,
                        )
                        .map_err(unreadable)?;
                        if schedules && edited.significant {
                            let alone =
                                tagmail_calendar::instance(edited.ics.as_bytes(), rid, false)
                                    .map_err(unreadable)?;
                            let request =
                                tagmail_calendar::request(alone.as_bytes()).map_err(unreadable)?;
                            messages.push((
                                REQUEST_SUFFIX.to_owned(),
                                attendees.clone(),
                                request,
                                Method::Request,
                            ));
                            if !edited.removed.is_empty() {
                                let cancel = tagmail_calendar::cancel(
                                    alone.as_bytes(),
                                    Some(&edited.removed),
                                    edited.sequence,
                                    now,
                                )
                                .map_err(unreadable)?;
                                messages.push((
                                    CANCEL_SUFFIX.to_owned(),
                                    edited.removed.clone(),
                                    cancel,
                                    Method::Cancel,
                                ));
                            }
                        }
                        edited
                    }
                    (Some((rid, CalScopeDto::Following)), Some(ics)) => {
                        let next_uid = new_uid();
                        let (original, rest) = tagmail_calendar::split(
                            ics, rid, &next_uid, &addresses, organized, now,
                        )
                        .map_err(|e| invalid("recurrenceId", e.to_string()))?;
                        // An unchanged rule is the rest's own, so the COUNT
                        // `split` lowered stays; a changed one counts from here.
                        let kept;
                        let rest_fields = if rule_changed {
                            &fields
                        } else {
                            let own = tagmail_calendar::parse(rest.as_bytes())
                                .ok()
                                .as_ref()
                                .and_then(tagmail_calendar::fields)
                                .ok_or_else(|| unreadable("the new series cannot be read"))?;
                            kept = EventFields {
                                recurrence: own.recurrence,
                                ..fields.clone()
                            };
                            &kept
                        };
                        let next = tagmail_calendar::edit_all(
                            rest.as_bytes(),
                            rid,
                            rest_fields,
                            adds_organizer,
                            agent,
                            false,
                            now,
                        )
                        .map_err(unreadable)?;
                        if schedules {
                            for (suffix, to, ics) in [
                                (REQUEST_SUFFIX.to_owned(), &master_guests, &original.ics),
                                (
                                    format!("{FOLLOWING_SUFFIX}{REQUEST_SUFFIX}"),
                                    &attendees,
                                    &next.ics,
                                ),
                            ] {
                                let request = tagmail_calendar::request(ics.as_bytes())
                                    .map_err(unreadable)?;
                                messages.push((suffix, to.clone(), request, Method::Request));
                            }
                            if !next.dropped.is_empty() {
                                let cancel = tagmail_calendar::cancel(
                                    next.ics.as_bytes(),
                                    Some(&next.dropped),
                                    next.sequence,
                                    now,
                                )
                                .map_err(unreadable)?;
                                messages.push((
                                    format!("{FOLLOWING_SUFFIX}{CANCEL_SUFFIX}"),
                                    next.dropped.clone(),
                                    cancel,
                                    Method::Cancel,
                                ));
                            }
                        }
                        let mut then = CalOp::new(
                            format!("{}{FOLLOWING_SUFFIX}", op.op_id),
                            account,
                            CalOpKind::Put,
                            next_uid,
                        );
                        then.calendar_href = Some(dto.calendar_href.clone());
                        following = Some((then, next.ics));
                        original
                    }
                    _ => {
                        let edited = match (&occurrence, stored_ics) {
                            (Some((rid, _)), Some(ics)) => tagmail_calendar::edit_all(
                                ics,
                                rid,
                                &fields,
                                adds_organizer,
                                agent,
                                organized,
                                now,
                            ),
                            _ => tagmail_calendar::edit(
                                stored_ics,
                                &uid,
                                &fields,
                                adds_organizer,
                                agent,
                                organized,
                                now,
                            ),
                        }
                        .map_err(unreadable)?;
                        if rule_changed
                            && !tagmail_calendar::parse(edited.ics.as_bytes())
                                .is_ok_and(|c| tagmail_calendar::starts_on_rule(&c))
                        {
                            return Err(invalid(
                                "recurrence",
                                "the series start is not on this rule",
                            ));
                        }
                        if schedules && edited.significant {
                            let request = tagmail_calendar::request(edited.ics.as_bytes())
                                .map_err(unreadable)?;
                            messages.push((
                                REQUEST_SUFFIX.to_owned(),
                                attendees.clone(),
                                request,
                                Method::Request,
                            ));
                            if !edited.removed.is_empty() {
                                let cancel = tagmail_calendar::cancel(
                                    edited.ics.as_bytes(),
                                    Some(&edited.removed),
                                    edited.sequence,
                                    now,
                                )
                                .map_err(unreadable)?;
                                messages.push((
                                    CANCEL_SUFFIX.to_owned(),
                                    edited.removed.clone(),
                                    cancel,
                                    Method::Cancel,
                                ));
                            }
                        }
                        edited
                    }
                };
                generated.extend(
                    self.send(
                        &op.op_id,
                        sender,
                        Titled {
                            summary: fields.summary.as_deref(),
                            description: fields.description.as_deref(),
                        },
                        messages,
                        &no_sender,
                    )
                    .await?,
                );
                ics = Some(edited.ics);
            }
            CalEditKindDto::Delete if matches!(&occurrence, Some((_, s)) if *s != CalScopeDto::All) =>
            {
                let (Some((rid, scope)), Some(s), Some(calendar)) = (&occurrence, &stored, &before)
                else {
                    return Err(invalid("href", "the event cannot be read"));
                };
                let declines = !organized && dto.send_decline == Some(true);
                let me = main.as_ref().and_then(|m| {
                    m.attendees
                        .iter()
                        .find(|a| addresses.iter().any(|x| a.is_address(x)))
                });
                if declines {
                    let Some(me) = me else {
                        return Err(invalid("sendDecline", "you are not invited to this event"));
                    };
                    op.attendee = Some(me.address.clone());
                    op.partstat = Some("DECLINED".to_owned());
                    op.identity_id = mine
                        .iter()
                        .find(|i| me.is_address(&i.address))
                        .or(default)
                        .map(|i| i.id);
                    op.recurrence_id = Some(match scope {
                        CalScopeDto::Following => format!("{}{rid}", executor::RANGE_PREFIX),
                        _ => rid.clone(),
                    });
                    if client {
                        let alone = tagmail_calendar::instance(
                            &s.ics,
                            rid,
                            *scope == CalScopeDto::Following,
                        )
                        .map_err(unreadable)?;
                        reply =
                            Some(tagmail_calendar::parse(alone.as_bytes()).map_err(unreadable)?);
                    }
                }
                let marks = me.filter(|_| !organized).map(|a| tagmail_calendar::Mine {
                    me: &a.address,
                    client: client || !declines,
                });
                op.kind = CalOpKind::Put;
                let mut messages = Vec::new();
                let edited = if *scope == CalScopeDto::This {
                    let edited = tagmail_calendar::delete_this(&s.ics, rid, organized, marks, now)
                        .map_err(unreadable)?;
                    let guests: Vec<String> = tagmail_calendar::fields_at(calendar, rid)
                        .iter()
                        .flat_map(|f| &f.attendees)
                        .map(|a| a.address.clone())
                        .collect();
                    if schedules {
                        let alone =
                            tagmail_calendar::instance(&s.ics, rid, false).map_err(unreadable)?;
                        let cancel = tagmail_calendar::cancel(
                            alone.as_bytes(),
                            Some(&guests),
                            edited.sequence,
                            now,
                        )
                        .map_err(unreadable)?;
                        messages.push((CANCEL_SUFFIX.to_owned(), guests, cancel, Method::Cancel));
                    }
                    edited
                } else {
                    let edited =
                        tagmail_calendar::delete_following(&s.ics, rid, organized, marks, now)
                            .map_err(unreadable)?;
                    if schedules {
                        let guests: Vec<String> = tagmail_calendar::fields(calendar)
                            .iter()
                            .flat_map(|f| &f.attendees)
                            .map(|a| a.address.clone())
                            .collect();
                        let request =
                            tagmail_calendar::request(edited.ics.as_bytes()).map_err(unreadable)?;
                        messages.push((
                            REQUEST_SUFFIX.to_owned(),
                            guests,
                            request,
                            Method::Request,
                        ));
                    }
                    edited
                };
                let summary = main.as_ref().and_then(|m| m.summary.clone());
                let description = main.as_ref().and_then(|m| m.description.clone());
                generated.extend(
                    self.send(
                        &op.op_id,
                        sender,
                        Titled {
                            summary: summary.as_deref(),
                            description: description.as_deref(),
                        },
                        messages,
                        &no_sender,
                    )
                    .await?,
                );
                ics = Some(edited.ics);
            }
            CalEditKindDto::Delete if !organized && dto.send_decline == Some(true) => {
                let (Some(calendar), Some(main)) = (&before, &main) else {
                    return Err(invalid("href", "the event cannot be read"));
                };
                let Some(me) = main
                    .attendees
                    .iter()
                    .find(|a| addresses.iter().any(|m| a.is_address(m)))
                else {
                    return Err(invalid("sendDecline", "you are not invited to this event"));
                };
                op.attendee = Some(me.address.clone());
                op.partstat = Some("DECLINED".to_owned());
                op.identity_id = mine
                    .iter()
                    .find(|i| me.is_address(&i.address))
                    .or(default)
                    .map(|i| i.id);
                reply = client.then(|| calendar.clone());
            }
            CalEditKindDto::Delete if !organized => op.reply_cancelled = true,
            CalEditKindDto::Delete => {
                let guests = before
                    .iter()
                    .flat_map(|c| &c.events)
                    .flat_map(|e| &e.attendees)
                    .any(|a| {
                        a.address_is_email && organizer.as_deref().is_none_or(|o| !a.is_address(o))
                    });
                if schedules && guests && sender.is_none() {
                    return Err(no_sender());
                }
                if let (Some(identity), Some(s), Some(main), Some(calendar)) =
                    (sender.filter(|_| schedules), &stored, &main, &before)
                {
                    let mut attendees: Vec<String> = Vec::new();
                    for a in calendar.events.iter().flat_map(|e| &e.attendees) {
                        if a.address_is_email
                            && !attendees.iter().any(|x| x.eq_ignore_ascii_case(&a.address))
                        {
                            attendees.push(a.address.clone());
                        }
                    }
                    let to = recipients(&attendees, &identity.address);
                    if !to.is_empty() {
                        let cancel = tagmail_calendar::cancel(
                            &s.ics,
                            Some(&attendees),
                            main.sequence + 1,
                            now,
                        )
                        .map_err(|e| invalid("event", e.to_string()))?;
                        generated.push(
                            itip(
                                &stores,
                                format!("{}{CANCEL_SUFFIX}", op.op_id),
                                identity,
                                to,
                                Titled {
                                    summary: main.summary.as_deref(),
                                    description: main.description.as_deref(),
                                },
                                cancel,
                                Method::Cancel,
                            )
                            .await
                            .map_err(compose_error)?,
                        );
                    }
                }
            }
            CalEditKindDto::Move => {
                if !dest_known {
                    return Err(invalid("destCalendarHref", "no such writable calendar"));
                }
                op.dest_href = dto.dest_calendar_href.clone();
            }
        }
        let op_id = op.op_id.clone();
        let sends = reply.is_some();
        let then = following
            .as_ref()
            .map(|(op, ics): &(CalOp, String)| (op.clone(), ics.as_str()));
        let fresh = record(&stores, op, ics.as_deref(), reply, generated, then)
            .await
            .map_err(compose_error)?;
        if !fresh {
            return self
                .existing_cal(&op_id)
                .await?
                .ok_or_else(|| WriteError::Conflict("the op id was just used".to_owned()));
        }
        executor::emit(&stores, &op_id).await;
        if sends {
            self.inner.outbox_wake.notify_one();
        }
        self.wake_calendar_ops();
        let dto = self
            .cal_op_dto(op_id)
            .await?
            .ok_or_else(|| WriteError::NotFound("no such op".to_owned()))?;
        Ok(Submitted::Created(dto))
    }
}
