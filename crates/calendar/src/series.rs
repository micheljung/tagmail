//! Edits of one occurrence, of an occurrence and the ones after it, and
//! of a whole series (appointments plan §4 M-G). An occurrence is named by
//! its RECURRENCE-ID as [`crate::Expansion::recurrence_ids`] writes it.

use calcard::common::PartialDateTime;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarDay, ICalendarEntry,
    ICalendarFrequency, ICalendarMonth, ICalendarParameterName, ICalendarParameterValue,
    ICalendarParticipationStatus, ICalendarPeriod, ICalendarProperty, ICalendarRecurrenceRule,
    ICalendarScheduleAgentValue, ICalendarValue, ICalendarWeekday,
};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

use crate::edit::{
    EditAttendee, EditOrganizer, Edited, EventFields, LocalTime, Opened, ROOT, TEXTS, Writing,
    bump, change, fields, fields_of, instance_of, master, new_attendee, normal, reply_override,
    schedule_agent, sequence_of, set_text, text_entry,
};
use crate::error::{ItipError, ParseError};
use crate::itip::{dtstamp, index, push, set_param, set_property};
use crate::model::{Calendar, EventTime, Frequency, ParticipationStatus, Recurrence};
use crate::parse::{attendee, event_time, parse};
use crate::tz::Zones;

const SECONDS_PER_DAY: i64 = 86_400;
/// The expansion's cap per event: a COUNT past it cannot be split.
pub const MAX_COUNT: usize = 1000;
const DATES: [ICalendarProperty; 2] = [ICalendarProperty::Exdate, ICalendarProperty::Rdate];

/// An occurrence of a series.
struct At {
    /// Its RECURRENCE-ID as the master's DTSTART writes it.
    local: LocalTime,
    instant: OffsetDateTime,
    master: u32,
    /// Its override.
    own: Option<u32>,
}

/// `YYYYMMDD`, `YYYYMMDDTHHMMSS[Z]` or `TZID=<id>:YYYYMMDDTHHMMSS`.
fn local_of(text: &str) -> Option<LocalTime> {
    let (zone, value) = match text.strip_prefix("TZID=") {
        Some(rest) => rest.rsplit_once(':').map(|(z, v)| (Some(z), v))?,
        None => (None, text),
    };
    let (value, utc) = match value.strip_suffix('Z') {
        Some(v) => (v, true),
        None => (value, false),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let (day, clock) = match value.split_once('T') {
        Some((d, c)) => (d, Some(c)),
        None => (value, None),
    };
    if day.len() != 8 || !digits(day) || clock.is_some_and(|c| c.len() != 6 || !digits(c)) {
        return None;
    }
    let two = |s: &str, at: usize| s[at..at + 2].parse::<u8>().ok();
    let date = Date::from_calendar_date(
        day[..4].parse().ok()?,
        Month::try_from(two(day, 4)?).ok()?,
        two(day, 6)?,
    )
    .ok()?;
    let Some(clock) = clock else {
        return (zone.is_none() && !utc).then_some(LocalTime::Date(date));
    };
    let time = Time::from_hms(two(clock, 0)?, two(clock, 2)?, two(clock, 4)?).ok()?;
    if utc && zone.is_some() {
        return None;
    }
    Some(LocalTime::DateTime {
        local: PrimitiveDateTime::new(date, time),
        zone: if utc {
            Some("UTC".to_owned())
        } else {
            zone.map(str::to_owned)
        },
    })
}

fn locate(calendar: &Calendar, recurrence_id: &str) -> Result<At, ItipError> {
    let missing = || ItipError::EventNotFound {
        uid: calendar
            .events
            .first()
            .map(|e| e.uid.clone())
            .unwrap_or_default(),
    };
    let local = local_of(recurrence_id).ok_or_else(missing)?;
    let zones = Zones::new(&calendar.raw);
    let entry = local.entry(ICalendarProperty::RecurrenceId);
    let instant = entry
        .values
        .first()
        .and_then(ICalendarValue::as_partial_date_time)
        .and_then(|v| event_time(v, entry.tz_id(), &zones))
        .ok_or_else(missing)?
        .instant;
    let master = master(calendar).ok_or_else(missing)?;
    let (id, own, certain) = instance_of(calendar, Some(instant)).ok_or_else(missing)?;
    if !own && !certain {
        return Err(missing());
    }
    let start = calendar
        .components
        .iter()
        .position(|c| *c == master)
        .map(|i| &calendar.events[i].start)
        .ok_or_else(missing)?;
    Ok(At {
        local: master_form(start, instant, &zones).ok_or_else(missing)?,
        instant,
        master,
        own: own.then_some(id),
    })
}

fn naive(stamp: i64) -> Option<chrono::NaiveDateTime> {
    chrono::DateTime::from_timestamp(stamp, 0).map(|t| t.naive_utc())
}

fn primitive(local: chrono::NaiveDateTime) -> Option<PrimitiveDateTime> {
    let t = OffsetDateTime::from_unix_timestamp(local.and_utc().timestamp()).ok()?;
    Some(PrimitiveDateTime::new(t.date(), t.time()))
}

/// `instant` written as `start` (a master's DTSTART) writes its times.
fn master_form(start: &EventTime, instant: OffsetDateTime, zones: &Zones) -> Option<LocalTime> {
    let wall = |t: OffsetDateTime| PrimitiveDateTime::new(t.date(), t.time());
    Some(match (&start.tzid, start.all_day, start.floating) {
        (_, true, _) => LocalTime::Date(instant.date()),
        (tzid, _, true) => LocalTime::DateTime {
            local: wall(instant),
            zone: tzid.clone(),
        },
        (None, _, _) => LocalTime::DateTime {
            local: wall(instant),
            zone: Some("UTC".to_owned()),
        },
        (Some(tzid), _, _) => LocalTime::DateTime {
            local: primitive(zones.to_local(tzid, naive(instant.unix_timestamp())?)?)?,
            zone: Some(tzid.clone()),
        },
    })
}

/// The master's start and end moved to the occurrence.
fn slot(calendar: &Calendar, at: &At) -> Option<(LocalTime, LocalTime)> {
    let master = fields_of(calendar, at.master)?;
    let length = master.end.stamp() - master.start.stamp();
    Some((at.local.clone(), at.local.plus(length)))
}

/// What the editor shows of the occurrence `recurrence_id`: its
/// override's fields, else the master's at its time.
pub fn fields_at(calendar: &Calendar, recurrence_id: &str) -> Option<EventFields> {
    let at = locate(calendar, recurrence_id).ok()?;
    if let Some(own) = at.own {
        return Some(EventFields {
            recurrence: fields_of(calendar, at.master)?.recurrence,
            ..fields_of(calendar, own)?
        });
    }
    let (start, end) = slot(calendar, &at)?;
    Some(EventFields {
        start,
        end,
        ..fields_of(calendar, at.master)?
    })
}

/// `edit` of the occurrence `recurrence_id` as an edit of the whole
/// series: only what the edit changed from the occurrence. Moved times move
/// the master's start and end as much, in its own form; a switch to or from
/// all day or another zone takes the edit's form.
pub fn rebase(calendar: &Calendar, recurrence_id: &str, edit: &EventFields) -> Option<EventFields> {
    let shown = fields_at(calendar, recurrence_id)?;
    let master = fields(calendar)?;
    let reformed =
        edit.start.is_date() != shown.start.is_date() || edit.start.zone() != shown.start.zone();
    let (start, end) = if edit.start == shown.start && edit.end == shown.end {
        (master.start.clone(), master.end.clone())
    } else if reformed {
        let start = edit
            .start
            .at(master.start.stamp() + edit.start.stamp() - shown.start.stamp());
        let end = edit
            .end
            .at(start.stamp() + edit.end.stamp() - edit.start.stamp());
        (start, end)
    } else {
        let start = master.start.plus(edit.start.stamp() - shown.start.stamp());
        let end = master.end.plus(edit.end.stamp() - shown.end.stamp());
        (start, end)
    };
    let end = if end.stamp() < start.stamp() {
        start.plus(if start.is_date() { SECONDS_PER_DAY } else { 0 })
    } else {
        end
    };
    let pick = |field: fn(&EventFields) -> Option<&str>| {
        if normal(field(edit)) == normal(field(&shown)) {
            field(&master).map(str::to_owned)
        } else {
            field(edit).map(str::to_owned)
        }
    };
    Some(EventFields {
        summary: pick(|f| f.summary.as_deref()),
        location: pick(|f| f.location.as_deref()),
        description: pick(|f| f.description.as_deref()),
        start,
        end,
        attendees: if same_guests(&edit.attendees, &shown.attendees) {
            master.attendees.clone()
        } else {
            edit.attendees.clone()
        },
        alarms: if edit.alarms == shown.alarms {
            master.alarms.clone()
        } else {
            edit.alarms.clone()
        },
        recurrence: if rule_eq(edit.recurrence.as_ref(), shown.recurrence.as_ref()) {
            master.recurrence.clone()
        } else {
            edit.recurrence.clone()
        },
    })
}

/// Whether two rules make the same occurrences as the editor sees them:
/// every part but `exdates`, and UNTIL by its instant and form (not the
/// TZID it was read in).
pub fn rule_eq(a: Option<&Recurrence>, b: Option<&Recurrence>) -> bool {
    let until = |r: &Recurrence| r.until.as_ref().map(|u| (u.instant, u.all_day, u.floating));
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.frequency == b.frequency
                && a.interval == b.interval
                && a.count == b.count
                && until(a) == until(b)
                && a.by_day == b.by_day
                && a.by_month_day == b.by_month_day
                && a.by_month == b.by_month
        }
        _ => false,
    }
}

/// Whether the master's first occurrence is its DTSTART, as a rule
/// anchored to the right day makes it; true when it does not repeat.
pub fn starts_on_rule(calendar: &Calendar) -> bool {
    let Some(id) = master(calendar) else {
        return true;
    };
    let Some(event) = calendar
        .components
        .iter()
        .position(|c| *c == id)
        .map(|i| &calendar.events[i])
    else {
        return true;
    };
    if event.recurrence.is_none() {
        return true;
    }
    let start = event.start.instant;
    rule_only(calendar, id).is_some_and(|rule| {
        rule.occurrences(start..start + time::Duration::SECOND)
            .first()
            .is_some_and(|o| o.start == start)
    })
}

fn same_guests(a: &[EditAttendee], b: &[EditAttendee]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|x| b.iter().any(|y| y.address.eq_ignore_ascii_case(&x.address)))
}

/// Applies `edit` of the occurrence `recurrence_id` to the whole series,
/// as [`rebase`] makes it, and to that occurrence's own override as it is.
pub fn edit_all(
    stored: &[u8],
    recurrence_id: &str,
    edit: &EventFields,
    organizer: Option<&EditOrganizer>,
    schedule_agent_client: Option<bool>,
    bump: bool,
    now: OffsetDateTime,
) -> Result<Edited, ItipError> {
    let calendar = parse(stored)?;
    let at = locate(&calendar, recurrence_id)?;
    let shown = fields_at(&calendar, recurrence_id).ok_or(ParseError::NoEvents)?;
    let series = rebase(&calendar, recurrence_id, edit).ok_or(ParseError::NoEvents)?;
    crate::edit::edit_parsed(
        Some(&calendar),
        "",
        &series,
        at.own.map(|id| Opened {
            id,
            shown: &shown,
            edit,
        }),
        &Writing {
            organizer,
            schedule_agent_client,
            bump,
            now,
        },
    )
}

/// Whether `recurrence_id` is the series' first occurrence, so "this and
/// following" is all of it.
pub fn starts_series(calendar: &Calendar, recurrence_id: &str) -> bool {
    locate(calendar, recurrence_id).is_ok_and(|at| {
        calendar
            .events
            .iter()
            .zip(&calendar.components)
            .find(|(_, c)| **c == at.master)
            .is_some_and(|(e, _)| {
                e.start.instant >= at.instant
                    || calendar
                        .occurrences(e.start.instant..at.instant)
                        .iter()
                        .all(|o| o.start >= at.instant)
            })
    })
}

/// Adds an override of `at` made from the master; its id.
fn add_override(raw: &mut ICalendar, calendar: &Calendar, at: &At) -> u32 {
    let component = reply_override(
        raw,
        calendar,
        at.master,
        &at.local.entry(ICalendarProperty::RecurrenceId),
    );
    let id = push(raw, component);
    raw.components[ROOT].component_ids.push(id);
    id
}

fn detach(raw: &mut ICalendar, keep: impl Fn(u32) -> bool) {
    raw.components[ROOT].component_ids.retain(|c| keep(*c));
}

/// Applies `edit` to the occurrence `recurrence_id` alone, as its
/// override (made from the master when it has none), as [`crate::edit`]
/// applies it to a master.
pub fn edit_this(
    stored: &[u8],
    recurrence_id: &str,
    edit: &EventFields,
    organizer: Option<&EditOrganizer>,
    schedule_agent_client: Option<bool>,
    bump: bool,
    now: OffsetDateTime,
) -> Result<Edited, ItipError> {
    let calendar = parse(stored)?;
    let at = locate(&calendar, recurrence_id)?;
    let before = fields_at(&calendar, recurrence_id).ok_or(ParseError::NoEvents)?;
    let mut raw = calendar.raw.clone();
    let id = match at.own {
        Some(id) => id,
        None => add_override(&mut raw, &calendar, &at),
    };
    let (significant, removed) = change(
        &mut raw,
        id,
        Some(&before),
        edit,
        organizer,
        schedule_agent_client,
    );
    let sequence = if significant && bump {
        self::bump(&mut raw, id, true, now)
    } else {
        sequence_of(&raw.components[index(id)])
    };
    raw.add_missing_timezones();
    Ok(Edited {
        ics: raw.to_string(),
        significant,
        sequence,
        removed,
        dropped: Vec::new(),
    })
}

/// How a write of an invitation's copy treats scheduling: `client` marks
/// my ATTENDEE `me` and the ORGANIZER SCHEDULE-AGENT=CLIENT in every VEVENT,
/// so a scheduling server sends nothing for it (RFC 6638 §7.1); else their
/// SCHEDULE-AGENT goes, so the server schedules it, and the ORGANIZER's
/// SCHEDULE-STATUS, so only the server's new one is read after the write.
#[derive(Debug, Clone, Copy)]
pub struct Mine<'a> {
    pub me: &'a str,
    pub client: bool,
}

fn mark(raw: &mut ICalendar, mine: Mine<'_>) {
    for component in &mut raw.components {
        for entry in &mut component.entries {
            let ours = match entry.name {
                ICalendarProperty::Organizer => true,
                ICalendarProperty::Attendee => {
                    attendee(entry).is_some_and(|a| a.is_address(mine.me))
                }
                _ => false,
            };
            if !ours {
                continue;
            }
            if mine.client {
                set_param(
                    entry,
                    ICalendarParameterName::ScheduleAgent,
                    ICalendarParameterValue::ScheduleAgent(ICalendarScheduleAgentValue::Client),
                );
            } else {
                let organizer = entry.name == ICalendarProperty::Organizer;
                entry.params.retain(|p| {
                    p.name != ICalendarParameterName::ScheduleAgent
                        && !(organizer && p.name == ICalendarParameterName::ScheduleStatus)
                });
            }
        }
    }
}

/// Removes the occurrence `recurrence_id`: an EXDATE on the master, and
/// its override gone. `sequence` is for its CANCEL; `mine` marks an
/// invitation's copy (see [`Mine`]).
pub fn delete_this(
    stored: &[u8],
    recurrence_id: &str,
    bump: bool,
    mine: Option<Mine<'_>>,
    now: OffsetDateTime,
) -> Result<Edited, ItipError> {
    let calendar = parse(stored)?;
    let at = locate(&calendar, recurrence_id)?;
    let mut raw = calendar.raw.clone();
    if let Some(mine) = mine {
        mark(&mut raw, mine);
    }
    raw.components[index(at.master)]
        .entries
        .push(at.local.entry(ICalendarProperty::Exdate));
    let own = at
        .own
        .map_or(0, |id| sequence_of(&raw.components[index(id)]) + 1);
    if let Some(id) = at.own {
        detach(&mut raw, |c| c != id);
    }
    let sequence = if bump {
        self::bump(&mut raw, at.master, true, now)
    } else {
        sequence_of(&raw.components[index(at.master)])
    };
    Ok(Edited {
        ics: raw.to_string(),
        significant: true,
        sequence: sequence.max(own),
        removed: Vec::new(),
        dropped: Vec::new(),
    })
}

/// The instants of an RDATE or EXDATE value.
fn value_instant(
    value: &ICalendarValue,
    tzid: Option<&str>,
    zones: &Zones,
) -> Option<OffsetDateTime> {
    let start = match value {
        ICalendarValue::PartialDateTime(v) => v.as_ref(),
        ICalendarValue::Period(
            ICalendarPeriod::Range { start, .. } | ICalendarPeriod::Duration { start, .. },
        ) => start,
        _ => return None,
    };
    event_time(start, tzid, zones).map(|t| t.instant)
}

/// Keeps the master's RDATE and EXDATE values whose instant `keep` takes.
fn keep_dates(
    component: &mut ICalendarComponent,
    tzid: Option<&str>,
    zones: &Zones,
    keep: impl Fn(OffsetDateTime) -> bool,
) {
    for entry in &mut component.entries {
        if !DATES.contains(&entry.name) {
            continue;
        }
        let zone = entry.tz_id().or(tzid).map(str::to_owned);
        entry
            .values
            .retain(|v| value_instant(v, zone.as_deref(), zones).is_none_or(&keep));
    }
    component
        .entries
        .retain(|e| !DATES.contains(&e.name) || !e.values.is_empty());
}

fn rules(
    component: &mut ICalendarComponent,
) -> impl Iterator<Item = &mut Box<calcard::icalendar::ICalendarRecurrenceRule>> {
    component
        .entries
        .iter_mut()
        .filter(|e| e.name == ICalendarProperty::Rrule)
        .flat_map(|e| &mut e.values)
        .filter_map(|v| match v {
            ICalendarValue::RecurrenceRule(rule) => Some(rule),
            _ => None,
        })
}

/// The series ending just before `at`: UNTIL one instant earlier, in the
/// form its DTSTART needs, and the RDATEs, EXDATEs and overrides from
/// `at` on gone.
fn truncate(calendar: &Calendar, at: &At, bump: bool, now: OffsetDateTime) -> Edited {
    let mut raw = calendar.raw.clone();
    let zones = Zones::new(&raw);
    let start = calendar
        .events
        .iter()
        .zip(&calendar.components)
        .find(|(_, c)| **c == at.master)
        .map(|(e, _)| e.start.clone());
    let tzid = start.as_ref().and_then(|s| s.tzid.as_deref());
    let last = at.instant.unix_timestamp() - 1;
    let until = match &start {
        Some(s) if s.all_day => PartialDateTime::from_date_timestamp(last),
        Some(s) if s.floating => PartialDateTime::from_naive_timestamp(last),
        _ => PartialDateTime::from_utc_timestamp(last),
    };
    let component = &mut raw.components[index(at.master)];
    keep_dates(component, tzid, &zones, |t| t < at.instant);
    for rule in rules(component) {
        rule.count = None;
        rule.until = Some(until.clone());
    }
    let later: Vec<u32> = calendar
        .events
        .iter()
        .zip(&calendar.components)
        .filter(|(e, _)| {
            e.recurrence_id
                .as_ref()
                .is_some_and(|r| r.instant >= at.instant)
        })
        .map(|(_, c)| *c)
        .collect();
    detach(&mut raw, |c| !later.contains(&c));
    let sequence = if bump {
        self::bump(&mut raw, at.master, true, now)
    } else {
        sequence_of(&raw.components[index(at.master)])
    };
    Edited {
        ics: raw.to_string(),
        significant: true,
        sequence,
        removed: Vec::new(),
        dropped: Vec::new(),
    }
}

/// Removes the occurrence `recurrence_id` and the ones after it.
pub fn delete_following(
    stored: &[u8],
    recurrence_id: &str,
    bump: bool,
    mine: Option<Mine<'_>>,
    now: OffsetDateTime,
) -> Result<Edited, ItipError> {
    let mut calendar = parse(stored)?;
    let at = locate(&calendar, recurrence_id)?;
    if let Some(mine) = mine {
        mark(&mut calendar.raw, mine);
    }
    Ok(truncate(&calendar, &at, bump, now))
}

/// The master alone, without RDATEs and EXDATEs: what its RRULE makes.
fn rule_only(calendar: &Calendar, master: u32) -> Option<Calendar> {
    master_only(&calendar.raw, master, &DATES)
}

/// The master `id` of `raw` alone with its time zones, without `drop`.
fn master_only(raw: &ICalendar, id: u32, drop: &[ICalendarProperty]) -> Option<Calendar> {
    let mut raw = raw.clone();
    let zones: Vec<u32> = raw.components[ROOT]
        .component_ids
        .iter()
        .copied()
        .filter(|c| raw.components[index(*c)].component_type == ICalendarComponentType::VTimezone)
        .collect();
    detach(&mut raw, |c| c == id || zones.contains(&c));
    raw.components[index(id)]
        .entries
        .retain(|e| !drop.contains(&e.name));
    parse(raw.to_string().as_bytes()).ok()
}

/// Splits the series at the occurrence `recurrence_id`, which its RRULE
/// makes: the series ending just before it, and the rest as a new object
/// for `uid` that starts there (DTSTART at the occurrence, the master's
/// length as DTEND or DURATION), with SEQUENCE 0, the overrides (the
/// occurrence's own too), RDATEs and EXDATEs from there on, and every
/// attendee but `mine` and delegated ones asked again (decision A).
pub fn split(
    stored: &[u8],
    recurrence_id: &str,
    uid: &str,
    mine: &[String],
    bump: bool,
    now: OffsetDateTime,
) -> Result<(Edited, String), ItipError> {
    let calendar = parse(stored)?;
    let at = locate(&calendar, recurrence_id)?;
    let refuse = |why: &str| Err(ItipError::from(ParseError::Malformed(why.to_owned())));
    let Some(rule) = rule_only(&calendar, at.master) else {
        return refuse("the series cannot be read");
    };
    let first = rule.events.first().map(|e| e.start.instant);
    let made = rule.expand(first.unwrap_or(at.instant)..at.instant + time::Duration::SECOND);
    if !made.occurrences.iter().any(|o| o.start == at.instant) {
        return refuse(
            "an added date cannot start the following ones; change it alone or all of them",
        );
    }
    let before = made
        .occurrences
        .iter()
        .filter(|o| o.start < at.instant)
        .count();
    let counted = calendar
        .events
        .iter()
        .any(|e| e.recurrence.as_ref().is_some_and(|r| r.count.is_some()));
    if counted && (made.truncated || made.occurrences.len() >= MAX_COUNT) {
        return refuse("too many occurrences before the split");
    }
    let original = truncate(&calendar, &at, bump, now);
    let (start, end) = slot(&calendar, &at).ok_or(ParseError::NoEvents)?;
    let mut raw = calendar.raw.clone();
    let zones = Zones::new(&raw);
    let tzid = calendar
        .events
        .iter()
        .zip(&calendar.components)
        .find(|(_, c)| **c == at.master)
        .and_then(|(e, _)| e.start.tzid.clone());
    let component = &mut raw.components[index(at.master)];
    set_property(component, start.entry(ICalendarProperty::Dtstart));
    if !component.has_property(&ICalendarProperty::Duration) {
        set_property(component, end.entry(ICalendarProperty::Dtend));
    }
    keep_dates(component, tzid.as_deref(), &zones, |t| t > at.instant);
    for rule in rules(component) {
        if let Some(count) = rule.count {
            rule.count = Some(
                count
                    .saturating_sub(u32::try_from(before).unwrap_or(u32::MAX))
                    .max(1),
            );
        }
    }
    let earlier: Vec<u32> = calendar
        .events
        .iter()
        .zip(&calendar.components)
        .filter(|(e, _)| {
            e.recurrence_id
                .as_ref()
                .is_some_and(|r| r.instant < at.instant)
        })
        .map(|(_, c)| *c)
        .collect();
    detach(&mut raw, |c| !earlier.contains(&c));
    let events: Vec<u32> = raw.components[ROOT]
        .component_ids
        .iter()
        .copied()
        .filter(|c| raw.components[index(*c)].component_type == ICalendarComponentType::VEvent)
        .collect();
    for id in events {
        let component = &mut raw.components[index(id)];
        set_property(component, text_entry(ICalendarProperty::Uid, uid));
        set_property(
            component,
            ICalendarEntry::new(ICalendarProperty::Sequence).with_value(0i64),
        );
        set_property(component, dtstamp(now));
        for entry in &mut component.entries {
            if entry.name == ICalendarProperty::Attendee
                && attendee(entry).is_some_and(|a| {
                    a.address_is_email
                        && a.partstat != ParticipationStatus::Delegated
                        && !mine.iter().any(|m| a.is_address(m))
                })
            {
                set_param(
                    entry,
                    ICalendarParameterName::Partstat,
                    ICalendarParameterValue::Partstat(ICalendarParticipationStatus::NeedsAction),
                );
                set_param(
                    entry,
                    ICalendarParameterName::Rsvp,
                    ICalendarParameterValue::Bool(true),
                );
            }
        }
    }
    Ok((original, raw.to_string()))
}

/// The object holding only the occurrence `recurrence_id`, for an iMIP
/// message about it alone (RFC 5546 §3.2.2), or with `and_after` about it
/// and the ones after it (RANGE=THISANDFUTURE).
pub fn instance(stored: &[u8], recurrence_id: &str, and_after: bool) -> Result<String, ItipError> {
    let calendar = parse(stored)?;
    let at = locate(&calendar, recurrence_id)?;
    let mut raw = calendar.raw.clone();
    let id = match at.own {
        Some(id) => id,
        None => add_override(&mut raw, &calendar, &at),
    };
    if and_after {
        for entry in &mut raw.components[index(id)].entries {
            if entry.name == ICalendarProperty::RecurrenceId {
                set_param(
                    entry,
                    ICalendarParameterName::Range,
                    ICalendarParameterValue::Bool(true),
                );
            }
        }
    }
    let events: Vec<u32> = raw
        .components
        .iter()
        .enumerate()
        .filter(|(_, c)| c.component_type == ICalendarComponentType::VEvent)
        .filter_map(|(i, _)| u32::try_from(i).ok())
        .collect();
    detach(&mut raw, |c| c == id || !events.contains(&c));
    Ok(raw.to_string())
}

/// The most instances a REPLY for an instance and the ones after it
/// (RANGE=THISANDFUTURE) is applied to.
const MAX_RANGED: usize = 100;
/// How far ahead such a REPLY reaches, 10 years.
const RANGED_DAYS: i64 = 3653;

/// The VEVENTs of the instance at `from` and the ones after it, an
/// override made from the master for each that has none, at most
/// [`MAX_RANGED`].
pub(crate) fn ranged(raw: &mut ICalendar, calendar: &Calendar, from: OffsetDateTime) -> Vec<u32> {
    let Some(master) = master(calendar) else {
        return Vec::new();
    };
    let Some(start) = calendar
        .components
        .iter()
        .position(|c| *c == master)
        .map(|i| calendar.events[i].start.clone())
    else {
        return Vec::new();
    };
    let zones = Zones::new(&calendar.raw);
    let window = from..from + time::Duration::days(RANGED_DAYS);
    let mut ids = Vec::new();
    for o in calendar.occurrences(window) {
        if ids.len() == MAX_RANGED {
            break;
        }
        let event = &calendar.events[o.event];
        let id = calendar.components[o.event];
        match &event.recurrence_id {
            Some(rid) if rid.instant >= from => ids.push(id),
            Some(_) => {}
            None if id == master && o.start >= from => {
                let Some(local) = master_form(&start, o.start, &zones) else {
                    continue;
                };
                let at = At {
                    local,
                    instant: o.start,
                    master,
                    own: None,
                };
                ids.push(add_override(raw, calendar, &at));
            }
            None => {}
        }
    }
    ids
}

/// After an edit of the master `before` → `edit`: each override takes the
/// text it shared with the master and the guests added or `removed`, and
/// is marked for client scheduling like the master. `stamp` raises the
/// SEQUENCE of those that changed or, with a move, of all.
pub(crate) fn follow(
    raw: &mut ICalendar,
    calendar: &Calendar,
    before: &EventFields,
    edit: &EventFields,
    removed: &[String],
    w: &Writing<'_>,
    skip: Option<u32>,
) {
    let added: Vec<&EditAttendee> = edit
        .attendees
        .iter()
        .filter(|a| {
            !before
                .attendees
                .iter()
                .any(|b| b.address.eq_ignore_ascii_case(&a.address))
        })
        .collect();
    let moved = before.start != edit.start;
    for (event, &id) in calendar.events.iter().zip(&calendar.components) {
        if event.recurrence_id.is_none() || skip == Some(id) {
            continue;
        }
        let Some(own) = fields_of(calendar, id) else {
            continue;
        };
        let component = &mut raw.components[index(id)];
        let mut changed = moved;
        for (name, pick) in TEXTS {
            if normal(pick(before)) != normal(pick(edit))
                && normal(pick(&own)) == normal(pick(before))
            {
                set_text(component, name, pick(edit));
                changed = true;
            }
        }
        let count = component.entries.len();
        component.entries.retain(|e| {
            e.name != ICalendarProperty::Attendee
                || !attendee(e).is_some_and(|a| removed.iter().any(|r| a.is_address(r)))
        });
        changed |= component.entries.len() != count;
        for a in &added {
            if !own
                .attendees
                .iter()
                .any(|o| o.address.eq_ignore_ascii_case(&a.address))
            {
                component.entries.push(new_attendee(a));
                changed = true;
            }
        }
        schedule_agent(component, w.schedule_agent_client);
        if changed && w.bump {
            self::bump(raw, id, true, w.now);
        }
    }
}

/// `value` moved by `wall` seconds of wall clock; a UTC value as `utc`
/// moves its Unix time, a date by whole days.
fn shifted(value: &PartialDateTime, wall: i64, utc: &dyn Fn(i64) -> i64) -> PartialDateTime {
    let Some(parsed) = value.to_date_time() else {
        return value.clone();
    };
    let at = parsed.date_time.and_utc().timestamp()
        - parsed.offset.map_or(0, |o| i64::from(o.local_minus_utc()));
    if !value.has_time() {
        PartialDateTime::from_date_timestamp(at + wall / SECONDS_PER_DAY * SECONDS_PER_DAY)
    } else if value.has_zone() {
        PartialDateTime::from_utc_timestamp(utc(at))
    } else {
        PartialDateTime::from_naive_timestamp(at + wall)
    }
}

fn shift_entries(
    component: &mut ICalendarComponent,
    names: &[ICalendarProperty],
    wall: i64,
    utc: &dyn Fn(i64) -> i64,
) {
    for entry in &mut component.entries {
        if !names.contains(&entry.name) {
            continue;
        }
        for value in &mut entry.values {
            match value {
                ICalendarValue::PartialDateTime(v) => **v = shifted(v, wall, utc),
                ICalendarValue::Period(ICalendarPeriod::Range { start, end }) => {
                    *start = shifted(start, wall, utc);
                    *end = shifted(end, wall, utc);
                }
                ICalendarValue::Period(ICalendarPeriod::Duration { start, .. }) => {
                    *start = shifted(start, wall, utc);
                }
                _ => {}
            }
        }
    }
}

/// After the master `id` of `calendar` moved from `from` to `to` in `raw`:
/// UNTIL (but one just written, `rule_written`), EXDATEs, RDATEs and the
/// overrides' RECURRENCE-IDs move as much wall clock in the master's zone
/// (UTC values too), and so do overrides that kept their instance's time,
/// but `keep`'s.
pub(crate) fn shift(
    raw: &mut ICalendar,
    calendar: &Calendar,
    id: u32,
    from: &LocalTime,
    to: &LocalTime,
    keep: Option<u32>,
    rule_written: bool,
) {
    if from.is_date() != to.is_date() {
        return;
    }
    let wall = to.stamp() - from.stamp();
    let zones = Zones::new(raw);
    let zone = to.zone().filter(|z| *z != "UTC").map(str::to_owned);
    let utc = |at: i64| {
        zone.as_deref()
            .and_then(|z| {
                let local = zones.to_local(z, naive(at)?)?;
                let moved = local + chrono::Duration::seconds(wall);
                Some(zones.to_utc(z, moved)?.and_utc().timestamp())
            })
            .unwrap_or(at + wall)
    };
    let component = &mut raw.components[index(id)];
    shift_entries(component, &DATES, wall, &utc);
    for rule in rules(component).filter(|_| !rule_written) {
        if let Some(until) = &rule.until {
            rule.until = Some(shifted(until, wall, &utc));
        }
    }
    for (event, &own) in calendar.events.iter().zip(&calendar.components) {
        let Some(rid) = &event.recurrence_id else {
            continue;
        };
        let names: &[ICalendarProperty] = if event.start.instant == rid.instant && keep != Some(own)
        {
            &[
                ICalendarProperty::RecurrenceId,
                ICalendarProperty::Dtstart,
                ICalendarProperty::Dtend,
            ]
        } else {
            &[ICalendarProperty::RecurrenceId]
        };
        shift_entries(&mut raw.components[index(own)], names, wall, &utc);
    }
}

const LAST_SECOND_OF_DAY: i64 = SECONDS_PER_DAY - 1;

/// `until` as UNTIL in the form `start` (the DTSTART) needs, as
/// [`truncate`] writes it: a DATE for all day, a floating time for
/// floating, else UTC. A date ends at its last second.
fn until_value(until: &EventTime, start: &LocalTime, zones: &Zones) -> PartialDateTime {
    let at = until.instant.unix_timestamp();
    let wall = if until.all_day && !start.is_date() {
        at + LAST_SECOND_OF_DAY
    } else {
        at
    };
    match start.zone() {
        _ if start.is_date() => PartialDateTime::from_date_timestamp(at),
        None => PartialDateTime::from_naive_timestamp(wall),
        Some(_) if !until.floating => PartialDateTime::from_utc_timestamp(at),
        Some(zone) => PartialDateTime::from_utc_timestamp(
            naive(wall)
                .and_then(|w| zones.to_utc(zone, w))
                .map_or(wall, |u| u.and_utc().timestamp()),
        ),
    }
}

fn ical_weekday(day: time::Weekday) -> ICalendarWeekday {
    match day {
        time::Weekday::Monday => ICalendarWeekday::Monday,
        time::Weekday::Tuesday => ICalendarWeekday::Tuesday,
        time::Weekday::Wednesday => ICalendarWeekday::Wednesday,
        time::Weekday::Thursday => ICalendarWeekday::Thursday,
        time::Weekday::Friday => ICalendarWeekday::Friday,
        time::Weekday::Saturday => ICalendarWeekday::Saturday,
        time::Weekday::Sunday => ICalendarWeekday::Sunday,
    }
}

/// Writes `rule` as the RRULE of the master `component` starting at
/// `start`, replacing the ones it had; RDATEs and EXDATEs stay.
pub(crate) fn write_rule(
    component: &mut ICalendarComponent,
    rule: &Recurrence,
    start: &LocalTime,
    zones: &Zones,
) {
    let value = ICalendarRecurrenceRule {
        freq: match rule.frequency {
            Frequency::Secondly => ICalendarFrequency::Secondly,
            Frequency::Minutely => ICalendarFrequency::Minutely,
            Frequency::Hourly => ICalendarFrequency::Hourly,
            Frequency::Daily => ICalendarFrequency::Daily,
            Frequency::Weekly => ICalendarFrequency::Weekly,
            Frequency::Monthly => ICalendarFrequency::Monthly,
            Frequency::Yearly => ICalendarFrequency::Yearly,
        },
        until: rule.until.as_ref().map(|u| until_value(u, start, zones)),
        count: rule.count,
        interval: (rule.interval > 1).then_some(rule.interval),
        byday: rule
            .by_day
            .iter()
            .map(|d| ICalendarDay {
                ordwk: d.ordinal,
                weekday: ical_weekday(d.weekday),
            })
            .collect(),
        bymonthday: rule.by_month_day.clone(),
        bymonth: rule
            .by_month
            .iter()
            .map(|m| ICalendarMonth::new(*m, false))
            .collect(),
        ..ICalendarRecurrenceRule::default()
    };
    set_property(
        component,
        ICalendarEntry::new(ICalendarProperty::Rrule)
            .with_value(ICalendarValue::RecurrenceRule(Box::new(value))),
    );
}

/// Takes the rule off the master `component`: RRULE, RDATE and EXDATE.
pub(crate) fn clear_rule(component: &mut ICalendarComponent) {
    component
        .entries
        .retain(|e| e.name != ICalendarProperty::Rrule && !DATES.contains(&e.name));
}

/// Deletes the overrides in `raw` of the master `id`: all of them with
/// `all`, else those whose RECURRENCE-ID its rule no longer makes. The
/// guests only they had (not in `keep`), once each.
pub(crate) fn drop_overrides(
    raw: &mut ICalendar,
    id: u32,
    all: bool,
    keep: &[EditAttendee],
) -> Vec<String> {
    let zones = Zones::new(raw);
    let alone = if all {
        None
    } else {
        master_only(raw, id, &[ICalendarProperty::Exdate])
    };
    let made = |instant: OffsetDateTime| {
        alone.as_ref().is_none_or(|c| {
            let expansion = c.expand(instant..instant + time::Duration::SECOND);
            expansion.truncated || expansion.occurrences.iter().any(|o| o.start == instant)
        })
    };
    let gone: Vec<u32> = raw.components[ROOT]
        .component_ids
        .iter()
        .copied()
        .filter(|&c| {
            let component = &raw.components[index(c)];
            if c == id || component.component_type != ICalendarComponentType::VEvent {
                return false;
            }
            let Some(entry) = component.property(&ICalendarProperty::RecurrenceId) else {
                return false;
            };
            all || entry
                .values
                .first()
                .and_then(ICalendarValue::as_partial_date_time)
                .and_then(|v| event_time(v, entry.tz_id(), &zones))
                .is_some_and(|t| !made(t.instant))
        })
        .collect();
    let mut dropped: Vec<String> = Vec::new();
    for &c in &gone {
        for a in raw.components[index(c)]
            .properties(&ICalendarProperty::Attendee)
            .filter_map(attendee)
        {
            if a.address_is_email
                && !keep.iter().any(|k| a.is_address(&k.address))
                && !dropped.iter().any(|d| d.eq_ignore_ascii_case(&a.address))
            {
                dropped.push(a.address);
            }
        }
    }
    detach(raw, |c| !gone.contains(&c));
    dropped
}

/// Whether the master's rule has parts [`crate::Recurrence`] cannot carry:
/// BYSETPOS, WKST, BYHOUR/BYMINUTE/BYSECOND, BYWEEKNO, BYYEARDAY, RSCALE,
/// SKIP, more than one RRULE, or any RDATE.
pub fn rule_hidden(calendar: &Calendar) -> bool {
    let Some(id) = master(calendar) else {
        return false;
    };
    let component = &calendar.raw.components[index(id)];
    let rules: Vec<_> = component
        .properties(&ICalendarProperty::Rrule)
        .flat_map(|e| &e.values)
        .filter_map(|v| match v {
            ICalendarValue::RecurrenceRule(rule) => Some(rule),
            _ => None,
        })
        .collect();
    component.has_property(&ICalendarProperty::Rdate)
        || rules.len() > 1
        || rules.iter().any(|r| {
            !r.bysetpos.is_empty()
                || r.wkst.is_some()
                || !r.byhour.is_empty()
                || !r.byminute.is_empty()
                || !r.bysecond.is_empty()
                || !r.byweekno.is_empty()
                || !r.byyearday.is_empty()
                || r.rscale.is_some()
                || r.skip.is_some()
        })
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-11-28 12:00 UTC);

    fn series(extra: &str, overrides: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:s\r\n\
             DTSTAMP:20261101T120000Z\r\nSEQUENCE:2\r\n\
             DTSTART;TZID=Europe/Zurich:20261201T090000\r\n\
             DTEND;TZID=Europe/Zurich:20261201T100000\r\nSUMMARY:Sync\r\n\
             RRULE:FREQ=DAILY{extra}\r\nEND:VEVENT\r\n{overrides}END:VCALENDAR\r\n"
        )
    }

    fn moved_override(day: u8) -> String {
        format!(
            "BEGIN:VEVENT\r\nUID:s\r\nDTSTAMP:20261101T120000Z\r\nSEQUENCE:2\r\n\
             RECURRENCE-ID;TZID=Europe/Zurich:202612{day:02}T090000\r\n\
             DTSTART;TZID=Europe/Zurich:202612{day:02}T110000\r\n\
             DTEND;TZID=Europe/Zurich:202612{day:02}T120000\r\nSUMMARY:Sync\r\nEND:VEVENT\r\n"
        )
    }

    fn starts(ics: &str, days: u8) -> Vec<OffsetDateTime> {
        parse(ics.as_bytes())
            .unwrap()
            .occurrences(
                datetime!(2026-11-01 0:00 UTC)
                    ..datetime!(2026-12-01 0:00 UTC) + time::Duration::days(i64::from(days)),
            )
            .iter()
            .map(|o| o.start)
            .collect()
    }

    #[test]
    fn rule_hidden_finds_parts_the_model_cannot_carry() {
        let hidden = |ics: &str| rule_hidden(&parse(ics.as_bytes()).unwrap());
        assert!(!hidden(&series(";INTERVAL=2;COUNT=5", "")));
        assert!(!hidden(
            &series("", "").replace("FREQ=DAILY", "FREQ=WEEKLY;BYDAY=MO,WE")
        ));
        assert!(hidden(
            &series("", "").replace("FREQ=DAILY", "FREQ=MONTHLY;BYDAY=TU;BYSETPOS=2")
        ));
        assert!(hidden(
            &series("", "").replace("FREQ=DAILY", "FREQ=WEEKLY;WKST=SU;BYDAY=MO")
        ));
        assert!(hidden(&series("", "").replace(
            "SUMMARY:Sync\r\n",
            "SUMMARY:Sync\r\nRDATE;TZID=Europe/Zurich:20261224T090000\r\n"
        )));
        assert!(hidden(&series(";BYHOUR=9,15", "")));
    }

    #[test]
    fn occurrence_ids_are_read_in_every_form() {
        assert_eq!(
            local_of("20261201"),
            Some(LocalTime::Date(time::macros::date!(2026 - 12 - 01)))
        );
        assert_eq!(
            local_of("TZID=Europe/Zurich:20261201T090000"),
            Some(LocalTime::DateTime {
                local: datetime!(2026-12-01 9:00),
                zone: Some("Europe/Zurich".into())
            })
        );
        assert!(
            matches!(local_of("20261201T080000Z"), Some(LocalTime::DateTime { zone: Some(z), .. }) if z == "UTC")
        );
        for bad in [
            "2026-12-01",
            "20261201T0800",
            "TZID=X:20261201T080000Z",
            "20261301",
        ] {
            assert_eq!(local_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn split_ends_the_series_before_and_starts_a_new_one_there() {
        let stored = series(
            ";COUNT=10",
            &format!("{}{}", moved_override(2), moved_override(5)),
        )
        .replace(
            "RRULE",
            "EXDATE;TZID=Europe/Zurich:20261203T090000,20261207T090000\r\nRRULE",
        );
        let (original, rest) = split(
            stored.as_bytes(),
            "TZID=Europe/Zurich:20261204T090000",
            "n",
            &[],
            true,
            NOW,
        )
        .unwrap();
        assert!(
            original.ics.contains("UNTIL=20261204T075959Z"),
            "{}",
            original.ics
        );
        assert!(
            !original.ics.contains("COUNT") && !original.ics.contains("20261205T"),
            "{}",
            original.ics
        );
        assert_eq!(original.sequence, 3);
        assert_eq!(
            starts(&original.ics, 10).len(),
            2,
            "the 1st and the moved 2nd"
        );
        assert!(rest.contains("UID:n") && !rest.contains("UID:s"), "{rest}");
        assert!(
            rest.contains("COUNT=7") && rest.contains("SEQUENCE:0"),
            "{rest}"
        );
        assert!(
            rest.contains("DTSTART;TZID=Europe/Zurich:20261204T090000"),
            "{rest}"
        );
        assert!(rest.contains("RECURRENCE-ID;TZID=Europe/Zurich:20261205T090000"));
        assert!(
            !rest.contains("20261202T") && !rest.contains("20261203T"),
            "{rest}"
        );
        assert_eq!(starts(&rest, 20).len(), 6, "7 made, one excluded");
    }

    #[test]
    fn split_of_a_date_or_floating_series_ends_in_its_own_form() {
        let all_day = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:d\r\n\
                       DTSTAMP:20261101T120000Z\r\nDTSTART;VALUE=DATE:20261201\r\n\
                       DTEND;VALUE=DATE:20261202\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let (original, rest) = split(all_day.as_bytes(), "20261215", "n", &[], false, NOW).unwrap();
        assert!(original.ics.contains("UNTIL=20261214"), "{}", original.ics);
        assert!(rest.contains("DTSTART;VALUE=DATE:20261215"), "{rest}");
        let floating = all_day
            .replace(";VALUE=DATE:20261201", ":20261201T090000")
            .replace(";VALUE=DATE:20261202", ":20261201T100000");
        let (original, _) =
            split(floating.as_bytes(), "20261215T090000", "n", &[], false, NOW).unwrap();
        assert!(
            original.ics.contains("UNTIL=20261215T085959;")
                || original.ics.contains("UNTIL=20261215T085959\r"),
            "{}",
            original.ics
        );
    }

    #[test]
    fn moving_a_series_shifts_its_exceptions() {
        let stored = series(
            "",
            &format!(
                "{}{}",
                moved_override(2),
                moved_override(3)
                    .replace("20261203T110000", "20261203T090000")
                    .replace("20261203T120000", "20261203T100000")
            ),
        )
        .replace("RRULE", "EXDATE:20261204T080000Z\r\nRRULE");
        let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
        let at = |h| LocalTime::DateTime {
            local: datetime!(2026-12-01 0:00).replace_hour(h).unwrap(),
            zone: Some("Europe/Zurich".into()),
        };
        wanted.start = at(10);
        wanted.end = at(11);
        wanted.summary = Some("Daily".into());
        let edited =
            crate::edit(Some(stored.as_bytes()), "s", &wanted, None, None, true, NOW).unwrap();
        let ics = &edited.ics;
        assert!(ics.contains("EXDATE:20261204T090000Z"), "{ics}");
        assert!(
            ics.contains("RECURRENCE-ID;TZID=Europe/Zurich:20261202T100000"),
            "{ics}"
        );
        assert!(
            ics.contains("DTSTART;TZID=Europe/Zurich:20261202T110000"),
            "a moved override keeps its time: {ics}"
        );
        assert!(
            ics.contains("DTSTART;TZID=Europe/Zurich:20261203T100000"),
            "{ics}"
        );
        assert!(
            !ics.contains("Sync"),
            "the overrides shared the title: {ics}"
        );
        let starts = starts(ics, 5);
        assert_eq!(starts.len(), 4, "{starts:?}");
        assert_eq!(starts[1], datetime!(2026-12-02 10:00 UTC));
    }

    #[test]
    fn an_occurrence_is_overridden_deleted_and_sent_alone() {
        let stored = series(";COUNT=3", "");
        let rid = "TZID=Europe/Zurich:20261202T090000";
        let calendar = parse(stored.as_bytes()).unwrap();
        let mut wanted = fields_at(&calendar, rid).unwrap();
        assert_eq!(
            wanted.start,
            LocalTime::DateTime {
                local: datetime!(2026-12-02 9:00),
                zone: Some("Europe/Zurich".into())
            }
        );
        wanted.summary = Some("Moved".into());
        let edited = edit_this(stored.as_bytes(), rid, &wanted, None, None, true, NOW).unwrap();
        assert!(
            edited
                .ics
                .contains("RECURRENCE-ID;TZID=Europe/Zurich:20261202T090000")
        );
        assert_eq!(edited.sequence, 3);
        let again = edit_this(edited.ics.as_bytes(), rid, &wanted, None, None, true, NOW).unwrap();
        assert_eq!(
            again.ics.matches("BEGIN:VEVENT").count(),
            2,
            "edited in place"
        );
        let only = instance(edited.ics.as_bytes(), rid, false).unwrap();
        assert_eq!(only.matches("BEGIN:VEVENT").count(), 1);
        assert!(
            only.contains("SUMMARY:Moved") && !only.contains("FREQ=DAILY"),
            "{only}"
        );
        let gone = delete_this(edited.ics.as_bytes(), rid, true, None, NOW).unwrap();
        assert!(
            gone.ics
                .contains("EXDATE;TZID=Europe/Zurich:20261202T090000"),
            "{}",
            gone.ics
        );
        assert_eq!(gone.ics.matches("BEGIN:VEVENT").count(), 1);
        assert_eq!(gone.sequence, 4, "above the override's 3");
        assert_eq!(starts(&gone.ics, 5).len(), 2);
        assert!(
            delete_this(
                stored.as_bytes(),
                "TZID=Europe/Zurich:20261202T100000",
                true,
                None,
                NOW
            )
            .is_err()
        );
    }

    #[test]
    fn an_occurrence_edit_rebases_onto_the_master() {
        let stored = series("", &moved_override(2));
        let calendar = parse(stored.as_bytes()).unwrap();
        let rid = "TZID=Europe/Zurich:20261203T090000";
        let mut wanted = fields_at(&calendar, rid).unwrap();
        wanted.start = wanted.start.plus(1800);
        wanted.end = wanted.end.plus(3600);
        let master = rebase(&calendar, rid, &wanted).unwrap();
        assert_eq!(
            master.start,
            LocalTime::DateTime {
                local: datetime!(2026-12-01 9:30),
                zone: Some("Europe/Zurich".into())
            }
        );
        assert_eq!(
            master.end,
            LocalTime::DateTime {
                local: datetime!(2026-12-01 11:00),
                zone: Some("Europe/Zurich".into())
            }
        );
        assert!(starts_series(
            &calendar,
            "TZID=Europe/Zurich:20261201T090000"
        ));
        assert!(!starts_series(&calendar, rid));
        let shown = "TZID=Europe/Zurich:20261202T090000";
        let mut from_override = fields_at(&calendar, shown).unwrap();
        from_override.location = Some("Room 2".into());
        let master = rebase(&calendar, shown, &from_override).unwrap();
        assert_eq!(
            master.start,
            fields(&calendar).unwrap().start,
            "the override keeps its own time"
        );
        assert_eq!(master.location.as_deref(), Some("Room 2"));
        let excluded = series("", "").replace(
            "RRULE",
            "EXDATE;TZID=Europe/Zurich:20261201T090000\r\nRRULE",
        );
        assert!(starts_series(&parse(excluded.as_bytes()).unwrap(), shown));
    }

    fn summaries(ics: &str) -> Vec<String> {
        ics.lines()
            .filter_map(|l| l.strip_prefix("SUMMARY:"))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn all_from_an_override_keeps_the_series_times_and_form() {
        let long = moved_override(2).replace("20261202T120000", "20261202T123000");
        let all_day = "BEGIN:VEVENT\r\nUID:s\r\nDTSTAMP:20261101T120000Z\r\nSEQUENCE:2\r\n\
                       RECURRENCE-ID;TZID=Europe/Zurich:20261203T090000\r\n\
                       DTSTART;VALUE=DATE:20261203\r\nDTEND;VALUE=DATE:20261204\r\n\
                       SUMMARY:Sync\r\nEND:VEVENT\r\n";
        let stored = series("", &format!("{long}{all_day}"));
        let calendar = parse(stored.as_bytes()).unwrap();
        for rid in [
            "TZID=Europe/Zurich:20261202T090000",
            "TZID=Europe/Zurich:20261203T090000",
        ] {
            let mut wanted = fields_at(&calendar, rid).unwrap();
            wanted.summary = Some("Daily".into());
            let master = rebase(&calendar, rid, &wanted).unwrap();
            let held = fields(&calendar).unwrap();
            assert_eq!(
                (&master.start, &master.end),
                (&held.start, &held.end),
                "{rid}"
            );
            let edited = edit_all(stored.as_bytes(), rid, &wanted, None, None, true, NOW).unwrap();
            assert_eq!(summaries(&edited.ics), ["Daily", "Daily", "Daily"], "{rid}");
            assert!(
                edited
                    .ics
                    .contains("DTSTART;TZID=Europe/Zurich:20261201T090000")
            );
            assert!(
                edited
                    .ics
                    .contains("DTEND;TZID=Europe/Zurich:20261201T100000")
            );
            assert!(
                edited
                    .ics
                    .contains("DTEND;TZID=Europe/Zurich:20261202T123000")
            );
            assert!(edited.ics.contains("DTSTART;VALUE=DATE:20261203"));
        }
    }

    #[test]
    fn following_from_a_moved_occurrence_keeps_it_an_override() {
        let stored = series(";COUNT=6", &moved_override(3));
        let rid = "TZID=Europe/Zurich:20261203T090000";
        let mut wanted = fields_at(&parse(stored.as_bytes()).unwrap(), rid).unwrap();
        wanted.summary = Some("Later".into());
        let (_, rest) = split(stored.as_bytes(), rid, "n", &[], true, NOW).unwrap();
        // An unchanged rule is sent as the rest has it, so its COUNT stays.
        wanted.recurrence = fields(&parse(rest.as_bytes()).unwrap()).unwrap().recurrence;
        let next = edit_all(rest.as_bytes(), rid, &wanted, None, None, false, NOW).unwrap();
        let ics = &next.ics;
        assert!(
            ics.contains("DTSTART;TZID=Europe/Zurich:20261203T090000"),
            "{ics}"
        );
        assert!(
            ics.contains("RECURRENCE-ID;TZID=Europe/Zurich:20261203T090000"),
            "{ics}"
        );
        assert!(
            ics.contains("DTSTART;TZID=Europe/Zurich:20261203T110000"),
            "{ics}"
        );
        assert!(ics.contains("COUNT=4"), "{ics}");
        assert_eq!(summaries(ics), ["Later", "Later"]);
    }

    #[test]
    fn utc_exceptions_move_by_wall_clock_across_dst() {
        let stored = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:w\r\n\
                      DTSTAMP:20261101T120000Z\r\nDTSTART;TZID=Europe/Zurich:20261020T090000\r\n\
                      DTEND;TZID=Europe/Zurich:20261020T100000\r\nRRULE:FREQ=WEEKLY\r\n\
                      EXDATE:20261103T080000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
        wanted.start = wanted.start.plus(7 * SECONDS_PER_DAY);
        wanted.end = wanted.end.plus(7 * SECONDS_PER_DAY);
        let edited =
            crate::edit(Some(stored.as_bytes()), "w", &wanted, None, None, true, NOW).unwrap();
        assert!(
            edited.ics.contains("EXDATE:20261110T080000Z"),
            "{}",
            edited.ics
        );
    }

    #[test]
    fn a_split_asks_guests_again_keeps_duration_and_refuses_added_dates() {
        let stored = series(";COUNT=6", "")
            .replace("DTEND;TZID=Europe/Zurich:20261201T100000", "DURATION:PT1H")
            .replace(
                "RRULE",
                "ATTENDEE;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\n\
             ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\r\n\
             RDATE;TZID=Europe/Zurich:20261202T150000\r\nRRULE",
            );
        let (_, rest) = split(
            stored.as_bytes(),
            "TZID=Europe/Zurich:20261203T090000",
            "n",
            &["me@example.com".to_owned()],
            true,
            NOW,
        )
        .unwrap();
        assert!(
            rest.contains("DURATION:PT1H") && !rest.contains("DTEND"),
            "{rest}"
        );
        assert!(
            rest.contains("PARTSTAT=ACCEPTED:mailto:me@example.com"),
            "{rest}"
        );
        assert!(
            rest.contains("ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:ann@example.com"),
            "{rest}"
        );
        assert!(!rest.contains("RDATE"), "{rest}");
        assert!(
            split(
                stored.as_bytes(),
                "TZID=Europe/Zurich:20261202T150000",
                "n",
                &[],
                true,
                NOW
            )
            .is_err()
        );
    }

    #[test]
    fn an_occurrence_named_in_utc_is_written_in_the_series_form() {
        let stored = series(";COUNT=3", "");
        let gone = delete_this(
            stored.as_bytes(),
            "20261202T080000Z",
            true,
            Some(Mine {
                me: "me@example.com",
                client: true,
            }),
            NOW,
        )
        .unwrap();
        assert!(
            gone.ics
                .contains("EXDATE;TZID=Europe/Zurich:20261202T090000"),
            "{}",
            gone.ics
        );
        let after = instance(stored.as_bytes(), "20261202T080000Z", true).unwrap();
        assert!(
            after.contains("RECURRENCE-ID;TZID=Europe/Zurich;RANGE=THISANDFUTURE:20261202T090000")
                || after.contains(
                    "RECURRENCE-ID;RANGE=THISANDFUTURE;TZID=Europe/Zurich:20261202T090000"
                ),
            "{after}"
        );
        let far = series("", "").replace("20261201T", "19900101T");
        assert!(
            delete_this(
                far.as_bytes(),
                "TZID=Europe/Zurich:20301201T090000",
                true,
                None,
                NOW
            )
            .is_err(),
            "an instance far past the scan is not certain"
        );
    }

    #[test]
    fn a_reply_for_the_following_instances_answers_each_of_them() {
        let stored = series(";COUNT=4", &moved_override(3))
            .replace(
                "RRULE",
                "ATTENDEE;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\nRRULE",
            )
            .replace(
                "SUMMARY:Sync\r\nEND",
                "ATTENDEE;PARTSTAT=ACCEPTED:mailto:ann@example.com\r\nSUMMARY:Sync\r\nEND",
            );
        let reply = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:s\r\n\
                     DTSTAMP:20261102T120000Z\r\n\
                     RECURRENCE-ID;RANGE=THISANDFUTURE;TZID=Europe/Zurich:20261202T090000\r\n\
                     DTSTART;TZID=Europe/Zurich:20261202T090000\r\n\
                     ATTENDEE;PARTSTAT=DECLINED:mailto:ann@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let applied = crate::apply_reply(stored.as_bytes(), reply.as_bytes(), "ann@example.com")
            .unwrap()
            .unwrap();
        assert_eq!(applied.matches("PARTSTAT=DECLINED").count(), 3, "{applied}");
        assert_eq!(
            applied.matches("PARTSTAT=ACCEPTED").count(),
            1,
            "the first stays: {applied}"
        );
        assert_eq!(
            crate::apply_reply(applied.as_bytes(), reply.as_bytes(), "ann@example.com").unwrap(),
            None
        );
    }

    #[test]
    fn my_copy_is_marked_for_the_server_or_unmarked() {
        let stored = series(";COUNT=3", "").replace(
            "RRULE",
            "ORGANIZER:mailto:boss@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\r\n\
             ATTENDEE;PARTSTAT=DELEGATED:mailto:bo@example.com\r\nRRULE",
        );
        let rid = "TZID=Europe/Zurich:20261202T090000";
        let local = delete_this(
            stored.as_bytes(),
            rid,
            false,
            Some(Mine {
                me: "me@example.com",
                client: true,
            }),
            NOW,
        )
        .unwrap();
        assert!(
            local
                .ics
                .contains("ORGANIZER;SCHEDULE-AGENT=CLIENT:mailto:boss@example.com"),
            "{}",
            local.ics
        );
        assert!(
            local
                .ics
                .contains("SCHEDULE-AGENT=CLIENT:mailto:me@example.com"),
            "{}",
            local.ics
        );
        let served = delete_following(
            local.ics.as_bytes(),
            "TZID=Europe/Zurich:20261203T090000",
            false,
            Some(Mine {
                me: "me@example.com",
                client: false,
            }),
            NOW,
        )
        .unwrap();
        assert!(!served.ics.contains("SCHEDULE-AGENT"), "{}", served.ics);
        let delivered = local
            .ics
            .replace("ORGANIZER;", "ORGANIZER;SCHEDULE-STATUS=1.2;");
        let served = delete_following(
            delivered.as_bytes(),
            "TZID=Europe/Zurich:20261203T090000",
            false,
            Some(Mine {
                me: "me@example.com",
                client: false,
            }),
            NOW,
        )
        .unwrap();
        assert!(!served.ics.contains("SCHEDULE-STATUS"), "{}", served.ics);
        let (_, rest) = split(stored.as_bytes(), rid, "n", &[], true, NOW).unwrap();
        assert!(
            rest.contains("PARTSTAT=DELEGATED:mailto:bo@example.com"),
            "{rest}"
        );
    }

    fn rule(frequency: Frequency) -> Recurrence {
        Recurrence {
            frequency,
            interval: 1,
            count: None,
            until: None,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_month: Vec::new(),
            exdates: Vec::new(),
        }
    }

    fn on(days: &[(Option<i16>, time::Weekday)]) -> Vec<crate::WeekdayNum> {
        days.iter()
            .map(|&(ordinal, weekday)| crate::WeekdayNum { ordinal, weekday })
            .collect()
    }

    fn until(instant: OffsetDateTime, all_day: bool, floating: bool) -> Option<EventTime> {
        Some(EventTime {
            instant,
            tzid: None,
            all_day,
            floating,
        })
    }

    /// The VEVENTs of `ics`, without the VTIMEZONEs before them.
    fn events(ics: &str) -> &str {
        ics.find("BEGIN:VEVENT").map_or(ics, |at| &ics[at..])
    }

    /// The unfolded RRULE lines of the VEVENTs of `ics`.
    fn rrule(ics: &str) -> String {
        events(ics)
            .replace("\r\n ", "")
            .lines()
            .filter(|l| l.starts_with("RRULE"))
            .collect::<Vec<_>>()
            .join("|")
    }

    fn edited(stored: &str, wanted: &EventFields) -> Edited {
        crate::edit(Some(stored.as_bytes()), "s", wanted, None, None, true, NOW).unwrap()
    }

    fn new_with(recurrence: Recurrence) -> String {
        let start = LocalTime::DateTime {
            local: datetime!(2026-12-01 9:00),
            zone: Some("Europe/Zurich".into()),
        };
        let fields = EventFields {
            summary: Some("Sync".into()),
            location: None,
            description: None,
            end: start.plus(3600),
            start,
            attendees: Vec::new(),
            alarms: Vec::new(),
            recurrence: Some(recurrence),
        };
        crate::edit(None, "n", &fields, None, None, true, NOW)
            .unwrap()
            .ics
    }

    #[test]
    fn presets_and_custom_rules_are_written_as_given() {
        use time::Weekday::{Monday, Tuesday, Wednesday};
        for (frequency, text) in [
            (Frequency::Daily, "RRULE:FREQ=DAILY"),
            (Frequency::Weekly, "RRULE:FREQ=WEEKLY"),
            (Frequency::Monthly, "RRULE:FREQ=MONTHLY"),
            (Frequency::Yearly, "RRULE:FREQ=YEARLY"),
        ] {
            assert_eq!(rrule(&new_with(rule(frequency))), text);
        }
        let custom = [
            (
                Recurrence {
                    interval: 2,
                    by_day: on(&[(None, Monday), (None, Wednesday)]),
                    ..rule(Frequency::Weekly)
                },
                "RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE",
            ),
            (
                Recurrence {
                    by_month_day: vec![1],
                    count: Some(3),
                    ..rule(Frequency::Monthly)
                },
                "RRULE:FREQ=MONTHLY;COUNT=3;BYMONTHDAY=1",
            ),
            (
                Recurrence {
                    by_day: on(&[(Some(2), Tuesday)]),
                    ..rule(Frequency::Monthly)
                },
                "RRULE:FREQ=MONTHLY;BYDAY=2TU",
            ),
        ];
        for (recurrence, text) in custom {
            assert_eq!(rrule(&new_with(recurrence)), text);
        }
    }

    #[test]
    fn until_takes_the_form_of_the_start() {
        let last_day = until(datetime!(2027-01-31 0:00 UTC), true, true);
        let weekly = |until| Recurrence {
            until,
            ..rule(Frequency::Weekly)
        };
        let all_day = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\n\
                       DTSTAMP:20261101T120000Z\r\nDTSTART;VALUE=DATE:20261201\r\n\
                       DTEND;VALUE=DATE:20261202\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let floating = all_day
            .replace(";VALUE=DATE:20261201", ":20261201T090000")
            .replace(";VALUE=DATE:20261202", ":20261201T100000");
        let zoned = series("", "").replace("RRULE:FREQ=DAILY\r\n", "");
        let write = |stored: &str, until| {
            let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
            wanted.recurrence = Some(weekly(until));
            rrule(&edited(stored, &wanted).ics)
        };
        assert_eq!(
            write(all_day, last_day.clone()),
            "RRULE:FREQ=WEEKLY;UNTIL=20270131"
        );
        assert_eq!(
            write(&floating, last_day.clone()),
            "RRULE:FREQ=WEEKLY;UNTIL=20270131T235959"
        );
        assert_eq!(
            write(
                &floating,
                until(datetime!(2027-01-31 9:00 UTC), false, true)
            ),
            "RRULE:FREQ=WEEKLY;UNTIL=20270131T090000"
        );
        assert_eq!(
            write(&zoned, last_day),
            "RRULE:FREQ=WEEKLY;UNTIL=20270131T225959Z",
            "the last day ends in the event's zone"
        );
        assert_eq!(
            write(&zoned, until(datetime!(2027-01-31 8:00 UTC), false, false)),
            "RRULE:FREQ=WEEKLY;UNTIL=20270131T080000Z"
        );
        assert_eq!(
            write(&zoned, until(datetime!(2027-01-31 9:00 UTC), false, true)),
            "RRULE:FREQ=WEEKLY;UNTIL=20270131T080000Z",
            "a wall clock is the event's zone"
        );
    }

    #[test]
    fn an_unchanged_rule_stays_byte_identical() {
        let stored = series("", "")
            .replace("FREQ=DAILY", "FREQ=MONTHLY;INTERVAL=1;BYDAY=TU;BYSETPOS=2")
            .replace(
                "RRULE",
                "EXDATE;TZID=Europe/Zurich:20261208T090000,20270112T090000\r\nRRULE",
            );
        let line = |ics: &str, name: &str| {
            events(ics)
                .lines()
                .find(|l| l.starts_with(name))
                .unwrap_or_default()
                .to_owned()
        };
        let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
        wanted.summary = Some("Renamed".into());
        let mut dto_like = wanted.clone();
        if let Some(r) = &mut dto_like.recurrence {
            r.exdates.clear();
        }
        for wanted in [wanted, dto_like] {
            let out = edited(&stored, &wanted);
            for name in ["RRULE", "EXDATE"] {
                assert_eq!(line(&out.ics, name), line(&stored, name), "{}", out.ics);
            }
            assert!(out.dropped.is_empty());
        }
    }

    #[test]
    fn rule_eq_ignores_exdates_and_the_until_zone() {
        let stored = series(";UNTIL=20261231T090000", "").replace(
            "RRULE",
            "EXDATE;TZID=Europe/Zurich:20261208T090000\r\nRRULE",
        );
        let held = fields(&parse(stored.as_bytes()).unwrap())
            .unwrap()
            .recurrence
            .unwrap();
        assert!(!held.exdates.is_empty() && held.until.as_ref().unwrap().tzid.is_some());
        let sent = Recurrence {
            exdates: Vec::new(),
            until: until(datetime!(2026-12-31 8:00 UTC), false, false),
            ..held.clone()
        };
        assert!(rule_eq(Some(&held), Some(&sent)));
        assert!(rule_eq(None, None));
        assert!(!rule_eq(Some(&held), None));
        let counted = Recurrence {
            count: Some(3),
            ..sent
        };
        assert!(!rule_eq(Some(&held), Some(&counted)));
    }

    fn override_with(day: u8, guests: &[&str]) -> String {
        let mut text = moved_override(day);
        for g in guests {
            text = text.replace(
                "SUMMARY:Sync\r\n",
                &format!("SUMMARY:Sync\r\nATTENDEE:mailto:{g}\r\n"),
            );
        }
        text
    }

    #[test]
    fn removing_the_rule_drops_exceptions_and_cancels_override_guests() {
        let stored = series(
            ";COUNT=10",
            &format!(
                "{}{}",
                override_with(2, &["ann@example.com", "only@example.com"]),
                override_with(3, &["ONLY@example.com"])
            ),
        )
        .replace(
            "SUMMARY:Sync\r\nRRULE",
            "SUMMARY:Sync\r\nATTENDEE:mailto:ann@example.com\r\n\
             EXDATE;TZID=Europe/Zurich:20261205T090000\r\n\
             RDATE;TZID=Europe/Zurich:20261224T090000\r\nRRULE",
        );
        let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
        wanted.recurrence = None;
        let out = edited(&stored, &wanted);
        for gone in ["RRULE", "EXDATE", "RDATE", "RECURRENCE-ID"] {
            assert!(!events(&out.ics).contains(gone), "{gone}: {}", out.ics);
        }
        assert!(
            out.ics
                .contains("DTSTART;TZID=Europe/Zurich:20261201T090000")
        );
        assert_eq!(out.dropped, ["only@example.com"]);
        assert_eq!(out.removed, ["only@example.com"]);
        assert_eq!((out.significant, out.sequence), (true, 3));
    }

    #[test]
    fn a_rule_change_alone_bumps_sequence_once() {
        let stored = series(
            "",
            &override_with(3, &[]).replace("SEQUENCE:2", "SEQUENCE:5"),
        );
        let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
        wanted.recurrence = Some(Recurrence {
            interval: 2,
            ..rule(Frequency::Daily)
        });
        let out = edited(&stored, &wanted);
        assert_eq!((out.significant, out.sequence), (true, 3));
        assert_eq!(rrule(&out.ics), "RRULE:FREQ=DAILY;INTERVAL=2");
        assert!(
            out.ics.contains("SEQUENCE:3\r\n") && out.ics.contains("SEQUENCE:5\r\n"),
            "the master once, its kept override not: {}",
            out.ics
        );
        assert!(out.dropped.is_empty() && out.removed.is_empty());
    }

    #[test]
    fn an_all_rule_change_drops_only_orphaned_overrides() {
        use time::Weekday::{Tuesday, Wednesday};
        // 2026-12-01 is a Tuesday: the 2nd is a Wednesday, the 3rd a Thursday.
        let stored = series(
            "",
            &format!(
                "{}{}",
                override_with(2, &["kept@example.com"]),
                override_with(3, &["ann@example.com", "gone@example.com"])
            ),
        )
        .replace(
            "SUMMARY:Sync\r\nRRULE",
            "SUMMARY:Sync\r\nATTENDEE:mailto:ann@example.com\r\nRRULE",
        );
        let rid = "TZID=Europe/Zurich:20261208T090000";
        let mut wanted = fields_at(&parse(stored.as_bytes()).unwrap(), rid).unwrap();
        wanted.recurrence = Some(Recurrence {
            by_day: on(&[(None, Tuesday), (None, Wednesday)]),
            ..rule(Frequency::Weekly)
        });
        let out = edit_all(stored.as_bytes(), rid, &wanted, None, None, true, NOW).unwrap();
        assert_eq!(rrule(&out.ics), "RRULE:FREQ=WEEKLY;BYDAY=TU,WE");
        assert!(
            out.ics
                .contains("RECURRENCE-ID;TZID=Europe/Zurich:20261202T090000")
        );
        assert!(!out.ics.contains("20261203T"), "{}", out.ics);
        assert_eq!(out.dropped, ["gone@example.com"]);
        assert_eq!(out.removed, ["gone@example.com"]);
        assert!(
            out.ics
                .contains("DTSTART;TZID=Europe/Zurich:20261201T090000")
        );
    }

    #[test]
    fn a_start_and_rule_change_compares_shifted_overrides_with_the_new_rule() {
        use time::Weekday::{Thursday, Tuesday};
        // 2026-12-07 is a Monday; the series makes Mondays and Fridays.
        let stored = series(";BYDAY=MO,FR;UNTIL=20261231T230000Z", "")
            .replace("FREQ=DAILY", "FREQ=WEEKLY")
            .replace("20261201T", "20261207T")
            .replace(
                "END:VEVENT\r\nEND:VCALENDAR",
                &format!(
                    "END:VEVENT\r\n{}{}END:VCALENDAR",
                    override_with(14, &["mon@example.com"]),
                    override_with(11, &["fri@example.com"])
                ),
            );
        let mut wanted = fields(&parse(stored.as_bytes()).unwrap()).unwrap();
        wanted.start = wanted.start.plus(SECONDS_PER_DAY);
        wanted.end = wanted.end.plus(SECONDS_PER_DAY);
        wanted.recurrence = Some(Recurrence {
            by_day: on(&[(None, Tuesday), (None, Thursday)]),
            until: until(datetime!(2027-01-15 22:59:59 UTC), false, false),
            ..rule(Frequency::Weekly)
        });
        let out = edited(&stored, &wanted);
        assert_eq!(
            rrule(&out.ics),
            "RRULE:FREQ=WEEKLY;UNTIL=20270115T225959Z;BYDAY=TU,TH",
            "the new UNTIL is not moved"
        );
        assert!(
            out.ics
                .contains("RECURRENCE-ID;TZID=Europe/Zurich:20261215T090000"),
            "the 2nd Monday, now a Tuesday, stays: {}",
            out.ics
        );
        assert!(
            !out.ics.contains("20261212T") && !out.ics.contains("20261211T"),
            "the Friday, now a Saturday, goes: {}",
            out.ics
        );
        assert_eq!(out.dropped, ["fri@example.com"]);
        assert_eq!(out.sequence, 3);
    }

    #[test]
    fn removing_the_rule_from_a_later_occurrence_keeps_the_series_start() {
        let stored = series(";COUNT=10", &override_with(2, &[]));
        let rid = "TZID=Europe/Zurich:20261204T090000";
        let calendar = parse(stored.as_bytes()).unwrap();
        let mut wanted = fields_at(&calendar, rid).unwrap();
        assert!(wanted.recurrence.is_some());
        wanted.recurrence = None;
        let series = rebase(&calendar, rid, &wanted).unwrap();
        assert_eq!(series.recurrence, None);
        let out = edit_all(stored.as_bytes(), rid, &wanted, None, None, true, NOW).unwrap();
        assert!(
            out.ics
                .contains("DTSTART;TZID=Europe/Zurich:20261201T090000"),
            "{}",
            out.ics
        );
        assert!(!events(&out.ics).contains("RRULE") && !out.ics.contains("RECURRENCE-ID"));
    }

    #[test]
    fn an_override_shows_the_series_rule_and_rebase_keeps_it() {
        let stored = series(";COUNT=10", &override_with(2, &[]));
        let calendar = parse(stored.as_bytes()).unwrap();
        let rid = "TZID=Europe/Zurich:20261202T090000";
        let shown = fields_at(&calendar, rid).unwrap();
        let held = fields(&calendar).unwrap().recurrence;
        assert_eq!(shown.recurrence, held);
        let mut sent = shown.clone();
        sent.summary = Some("Renamed".into());
        assert_eq!(rebase(&calendar, rid, &sent).unwrap().recurrence, held);
    }

    #[test]
    fn starts_on_rule_checks_the_first_occurrence() {
        let starts = |ics: &str| starts_on_rule(&parse(ics.as_bytes()).unwrap());
        // 2026-12-01 is a Tuesday.
        assert!(starts(&series(";BYDAY=TU", "").replace("DAILY", "WEEKLY")));
        assert!(!starts(&series(";BYDAY=MO", "").replace("DAILY", "WEEKLY")));
        assert!(!starts(
            &series(";BYMONTHDAY=15", "").replace("DAILY", "MONTHLY")
        ));
        assert!(starts(&series("", "").replace("RRULE:FREQ=DAILY\r\n", "")));
        assert!(starts(&series("", "").replace(
            "RRULE",
            "EXDATE;TZID=Europe/Zurich:20261201T090000\r\nRRULE"
        )));
    }
}
