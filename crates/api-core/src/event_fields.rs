//! The event editor's fields (plan §4 M-F) between their DTO and the
//! calendar crate, shared by `GET /api/calendar/events/{accountId}/{href}`
//! and the engine's edit ops.

use tagmail_calendar::{
    EditAttendee, EventFields, EventTime, Frequency, LocalTime, ParticipationStatus, Recurrence,
    WeekdayNum,
};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset, Weekday};

use crate::calendar_dto::{
    CalEventDto, EventAttendeeDto, EventDetailDto, EventFieldsDto, FrequencyDto,
    InvitationOrganizerDto, PartstatDto, RecurrenceDto, WeekdayDto, WeekdayNumDto,
};

const MAX_TEXT: usize = 8 * 1024;
const MAX_DESCRIPTION: usize = 64 * 1024;
const MAX_ADDRESS: usize = 254;
const MAX_ATTENDEES: usize = 200;
const MAX_ALARMS: usize = 10;
/// Four weeks.
const MAX_ALARM_MINUTES: i64 = 4 * 7 * 24 * 60;
const UTC: &str = "UTC";
const MAX_TZID: usize = 128;

/// A field of an edit that is not acceptable, and why.
pub type Invalid = (&'static str, String);

fn date_text(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}

fn local_text(t: &LocalTime) -> String {
    match t {
        LocalTime::Date(d) => date_text(*d),
        LocalTime::DateTime { local, .. } => format!(
            "{}T{:02}:{:02}:{:02}",
            date_text(local.date()),
            local.hour(),
            local.minute(),
            local.second()
        ),
    }
}

fn partstat_dto(p: &ParticipationStatus) -> PartstatDto {
    match p {
        ParticipationStatus::NeedsAction => PartstatDto::NeedsAction,
        ParticipationStatus::Accepted => PartstatDto::Accepted,
        ParticipationStatus::Declined => PartstatDto::Declined,
        ParticipationStatus::Tentative => PartstatDto::Tentative,
        ParticipationStatus::Delegated => PartstatDto::Delegated,
        ParticipationStatus::Other(_) => PartstatDto::Other,
    }
}

fn wall_clock(t: OffsetDateTime) -> String {
    format!(
        "{}T{:02}:{:02}:{:02}",
        t.date(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// `YYYY-MM-DD` all day, a wall clock when floating, else UTC with `Z`.
pub(crate) fn time_text(t: &EventTime) -> String {
    if t.all_day {
        t.instant.date().to_string()
    } else if t.floating {
        wall_clock(t.instant)
    } else {
        format!("{}Z", wall_clock(t.instant.to_offset(UtcOffset::UTC)))
    }
}

pub(crate) fn weekday_dto(weekday: Weekday) -> WeekdayDto {
    match weekday {
        Weekday::Monday => WeekdayDto::Mo,
        Weekday::Tuesday => WeekdayDto::Tu,
        Weekday::Wednesday => WeekdayDto::We,
        Weekday::Thursday => WeekdayDto::Th,
        Weekday::Friday => WeekdayDto::Fr,
        Weekday::Saturday => WeekdayDto::Sa,
        Weekday::Sunday => WeekdayDto::Su,
    }
}

pub(crate) fn frequency_dto(frequency: Frequency) -> FrequencyDto {
    match frequency {
        Frequency::Secondly => FrequencyDto::Secondly,
        Frequency::Minutely => FrequencyDto::Minutely,
        Frequency::Hourly => FrequencyDto::Hourly,
        Frequency::Daily => FrequencyDto::Daily,
        Frequency::Weekly => FrequencyDto::Weekly,
        Frequency::Monthly => FrequencyDto::Monthly,
        Frequency::Yearly => FrequencyDto::Yearly,
    }
}

pub(crate) fn recurrence_dto(r: &Recurrence) -> RecurrenceDto {
    RecurrenceDto {
        frequency: frequency_dto(r.frequency),
        interval: r.interval,
        count: r.count,
        until: r.until.as_ref().map(time_text),
        by_day: r
            .by_day
            .iter()
            .map(|d| WeekdayNumDto {
                ordinal: d.ordinal,
                weekday: weekday_dto(d.weekday),
            })
            .collect(),
        by_month_day: r.by_month_day.clone(),
        by_month: r.by_month.clone(),
        exdates: r.exdates.iter().map(time_text).collect(),
    }
}

pub fn fields_dto(f: &EventFields) -> EventFieldsDto {
    let tzid = match &f.start {
        LocalTime::Date(_) => None,
        LocalTime::DateTime { zone, .. } => zone.clone(),
    };
    EventFieldsDto {
        summary: f.summary.clone(),
        location: f.location.clone(),
        description: f.description.clone(),
        start: local_text(&f.start),
        end: local_text(&f.end),
        all_day: f.start.is_date(),
        tzid,
        attendees: f
            .attendees
            .iter()
            .map(|a| EventAttendeeDto {
                email: a.address.clone(),
                name: a.name.clone(),
                partstat: Some(partstat_dto(&a.partstat)),
            })
            .collect(),
        alarms: f.alarms.clone(),
        recurrence: f.recurrence.as_ref().map(recurrence_dto),
    }
}

/// Whether the event's ORGANIZER is absent or one of `mine`.
pub fn organized_by(organizer: Option<&str>, mine: &[String]) -> bool {
    organizer.is_none_or(|o| mine.iter().any(|m| m.eq_ignore_ascii_case(o)))
}

/// The editor's view of a cached event, or of its occurrence
/// `recurrence_id`; `None` when it does not parse or has no such one.
pub fn detail(
    event: &CalEventDto,
    mine: &[String],
    recurrence_id: Option<&str>,
) -> Option<EventDetailDto> {
    let calendar = tagmail_calendar::parse(event.ics.as_bytes()).ok()?;
    let master = tagmail_calendar::fields(&calendar)?;
    let fields = match recurrence_id {
        Some(rid) => tagmail_calendar::fields_at(&calendar, rid)?,
        None => master.clone(),
    };
    let main = calendar
        .events
        .iter()
        .find(|e| e.recurrence_id.is_none())
        .or_else(|| calendar.events.first())?;
    Some(EventDetailDto {
        account_id: event.account_id,
        calendar_href: event.calendar_href.clone(),
        href: event.href.clone(),
        etag: event.etag.clone(),
        uid: event.uid.clone(),
        sequence: main.sequence,
        organizer: main.organizer.as_ref().map(|o| InvitationOrganizerDto {
            name: o.name.clone(),
            email: o.address.clone(),
            alt_email: o
                .email
                .clone()
                .filter(|e| !e.eq_ignore_ascii_case(&o.address)),
        }),
        organized_by_me: organized_by(main.organizer.as_ref().map(|o| o.address.as_str()), mine),
        recurring: main.recurrence.is_some(),
        fixed_all_day: tagmail_calendar::has_exceptions(&calendar)
            || tagmail_calendar::has_until(&calendar),
        rule_hidden: tagmail_calendar::rule_hidden(&calendar),
        master_start: local_text(&master.start),
        fields: fields_dto(&fields),
    })
}

fn text(
    field: &'static str,
    value: &Option<String>,
    max: usize,
) -> Result<Option<String>, Invalid> {
    let value = value
        .as_deref()
        .map(|v| v.replace("\r\n", "\n").replace('\r', "\n"));
    let value = value.as_deref().map(str::trim).filter(|v| !v.is_empty());
    match value {
        Some(v) if v.len() > max || v.chars().any(|c| c.is_control() && c != '\n' && c != '\t') => {
            Err((
                field,
                format!("at most {max} bytes, without control characters"),
            ))
        }
        v => Ok(v.map(str::to_owned)),
    }
}

fn local(
    field: &'static str,
    value: &str,
    all_day: bool,
    zone: &Option<String>,
) -> Result<LocalTime, Invalid> {
    let bad = || {
        (
            field,
            "not a date (YYYY-MM-DD) or wall clock time (YYYY-MM-DDTHH:MM:SS)".to_owned(),
        )
    };
    let (day, clock) = match value.split_once('T') {
        Some((day, clock)) if !all_day => (day, Some(clock)),
        None if all_day => (value, None),
        _ => return Err(bad()),
    };
    let number = |s: Option<&str>, len: usize| {
        s.filter(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<i32>().ok())
    };
    let mut parts = day.split('-');
    let (Some(y), Some(m), Some(d), None) = (
        number(parts.next(), 4),
        number(parts.next(), 2),
        number(parts.next(), 2),
        parts.next(),
    ) else {
        return Err(bad());
    };
    let date = Month::try_from(u8::try_from(m).unwrap_or(0))
        .ok()
        .and_then(|m| Date::from_calendar_date(y, m, u8::try_from(d).ok()?).ok())
        .ok_or_else(bad)?;
    let Some(clock) = clock else {
        return Ok(LocalTime::Date(date));
    };
    let mut parts = clock.split(':');
    let (Some(h), Some(min), s, None) = (
        number(parts.next(), 2),
        number(parts.next(), 2),
        parts.next(),
        parts.next(),
    ) else {
        return Err(bad());
    };
    let s = match s {
        Some(s) => number(Some(s), 2).ok_or_else(bad)?,
        None => 0,
    };
    let time = Time::from_hms(
        u8::try_from(h).unwrap_or(99),
        u8::try_from(min).unwrap_or(99),
        u8::try_from(s).unwrap_or(99),
    )
    .map_err(|_| bad())?;
    Ok(LocalTime::DateTime {
        local: PrimitiveDateTime::new(date, time),
        zone: zone.clone(),
    })
}

fn address(value: &str) -> Result<String, Invalid> {
    let value = value.trim();
    let ok = value.len() <= MAX_ADDRESS
        && value
            .split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty())
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>:;,\"".contains(c));
    ok.then(|| value.to_owned())
        .ok_or(("attendees", format!("{value:?} is not a mail address")))
}

fn weekday(w: WeekdayDto) -> Weekday {
    match w {
        WeekdayDto::Mo => Weekday::Monday,
        WeekdayDto::Tu => Weekday::Tuesday,
        WeekdayDto::We => Weekday::Wednesday,
        WeekdayDto::Th => Weekday::Thursday,
        WeekdayDto::Fr => Weekday::Friday,
        WeekdayDto::Sa => Weekday::Saturday,
        WeekdayDto::Su => Weekday::Sunday,
    }
}

/// `UNTIL` in a form [`time_text`] writes: a date (the inclusive last day),
/// a floating wall clock or UTC with `Z`.
fn until(value: &str) -> Result<EventTime, Invalid> {
    let bad = || {
        (
            "recurrence",
            "until is not YYYY-MM-DD, YYYY-MM-DDTHH:MM:SS or YYYY-MM-DDTHH:MM:SSZ".to_owned(),
        )
    };
    let (clock, utc) = match value.strip_suffix('Z') {
        Some(v) => (v, true),
        None => (value, false),
    };
    let all_day = !clock.contains('T');
    if all_day && utc {
        return Err(bad());
    }
    let instant = match local("recurrence", clock, all_day, &None).map_err(|_| bad())? {
        LocalTime::Date(d) => d.midnight().assume_utc(),
        LocalTime::DateTime { local, .. } => local.assume_utc(),
    };
    Ok(EventTime {
        instant,
        tzid: None,
        all_day,
        floating: !utc,
    })
}

/// The calendar's rule of `dto`, without its ignored `exdates`. No value
/// is bounded: a rule another client stored must come back unchanged.
pub fn recurrence_of(dto: &RecurrenceDto) -> Result<Recurrence, Invalid> {
    Ok(Recurrence {
        frequency: match dto.frequency {
            FrequencyDto::Secondly => Frequency::Secondly,
            FrequencyDto::Minutely => Frequency::Minutely,
            FrequencyDto::Hourly => Frequency::Hourly,
            FrequencyDto::Daily => Frequency::Daily,
            FrequencyDto::Weekly => Frequency::Weekly,
            FrequencyDto::Monthly => Frequency::Monthly,
            FrequencyDto::Yearly => Frequency::Yearly,
        },
        interval: dto.interval,
        count: dto.count,
        until: dto.until.as_deref().map(until).transpose()?,
        by_day: dto
            .by_day
            .iter()
            .map(|d| WeekdayNum {
                ordinal: d.ordinal,
                weekday: weekday(d.weekday),
            })
            .collect(),
        by_month_day: dto.by_month_day.clone(),
        by_month: dto.by_month.clone(),
        exdates: Vec::new(),
    })
}

/// Checks an edit's fields. `known_zone` says whether a TZID can be
/// written; the stored event's own TZID is always kept.
pub fn fields_of(
    dto: &EventFieldsDto,
    known_zone: impl Fn(&str) -> bool,
) -> Result<EventFields, Invalid> {
    let zone = match dto.tzid.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(z) if z.eq_ignore_ascii_case(UTC) => Some(UTC.to_owned()),
        Some(z) if z.len() <= MAX_TZID && known_zone(z) => Some(z.to_owned()),
        Some(z) => return Err(("tzid", format!("unknown time zone {z:?}"))),
    };
    let start = local("start", &dto.start, dto.all_day, &zone)?;
    let end = local("end", &dto.end, dto.all_day, &zone)?;
    let ordered = match (&start, &end) {
        (LocalTime::Date(s), LocalTime::Date(e)) => e > s,
        (LocalTime::DateTime { local: s, .. }, LocalTime::DateTime { local: e, .. }) => e >= s,
        _ => false,
    };
    if !ordered {
        return Err(("end", "the end must not be before the start".to_owned()));
    }
    if dto.attendees.len() > MAX_ATTENDEES {
        return Err(("attendees", format!("at most {MAX_ATTENDEES}")));
    }
    let mut attendees: Vec<EditAttendee> = Vec::new();
    for a in &dto.attendees {
        let email = address(&a.email)?;
        if attendees
            .iter()
            .any(|x| x.address.eq_ignore_ascii_case(&email))
        {
            continue;
        }
        attendees.push(EditAttendee {
            address: email,
            name: text("attendees", &a.name, MAX_TEXT)?,
            partstat: ParticipationStatus::NeedsAction,
        });
    }
    if dto.alarms.len() > MAX_ALARMS
        || dto
            .alarms
            .iter()
            .any(|m| !(0..=MAX_ALARM_MINUTES).contains(m))
    {
        return Err((
            "alarms",
            format!("at most {MAX_ALARMS}, each 0 to {MAX_ALARM_MINUTES} minutes before"),
        ));
    }
    let recurrence = dto.recurrence.as_ref().map(recurrence_of).transpose()?;
    Ok(EventFields {
        summary: text("summary", &dto.summary, MAX_TEXT)?,
        location: text("location", &dto.location, MAX_TEXT)?,
        description: text("description", &dto.description, MAX_DESCRIPTION)?,
        start,
        end,
        attendees,
        alarms: dto.alarms.clone(),
        recurrence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dto() -> EventFieldsDto {
        EventFieldsDto {
            summary: Some(" Lunch ".into()),
            location: None,
            description: Some(String::new()),
            start: "2026-12-01T12:00:00".into(),
            end: "2026-12-01T13:00".into(),
            all_day: false,
            tzid: Some("Europe/Zurich".into()),
            attendees: vec![
                EventAttendeeDto {
                    email: "ann@example.com".into(),
                    name: None,
                    partstat: None,
                },
                EventAttendeeDto {
                    email: "ANN@example.com".into(),
                    name: None,
                    partstat: None,
                },
            ],
            alarms: vec![10],
            recurrence: None,
        }
    }

    fn rule(frequency: FrequencyDto) -> RecurrenceDto {
        RecurrenceDto {
            frequency,
            interval: 1,
            count: None,
            until: None,
            by_day: vec![],
            by_month_day: vec![],
            by_month: vec![],
            exdates: vec![],
        }
    }

    #[test]
    fn preset_rules_are_accepted() {
        for frequency in [
            FrequencyDto::Daily,
            FrequencyDto::Weekly,
            FrequencyDto::Monthly,
            FrequencyDto::Yearly,
        ] {
            let mut d = dto();
            d.recurrence = Some(rule(frequency));
            fields_of(&d, |_| true).unwrap();
            let r = recurrence_of(&rule(frequency)).unwrap();
            assert_eq!(frequency_dto(r.frequency), frequency);
            assert_eq!((r.interval, r.count, r.until), (1, None, None));
        }
    }

    #[test]
    fn bad_until_is_rejected() {
        for bad in [
            "tomorrow",
            "2026-12-01Z",
            "20261201",
            "2026-13-01",
            "2026-12-01T25:00:00Z",
        ] {
            let mut d = dto();
            d.recurrence = Some(RecurrenceDto {
                until: Some(bad.into()),
                ..rule(FrequencyDto::Weekly)
            });
            assert_eq!(
                fields_of(&d, |_| true).unwrap_err().0,
                "recurrence",
                "{bad}"
            );
        }
    }

    #[test]
    fn rules_round_trip_through_the_calendar_model() {
        for until in ["2027-01-31", "2027-01-31T09:00:00", "2027-01-31T08:00:00Z"] {
            let dto = RecurrenceDto {
                interval: 2,
                until: Some(until.into()),
                by_day: vec![
                    WeekdayNumDto {
                        ordinal: None,
                        weekday: WeekdayDto::Mo,
                    },
                    WeekdayNumDto {
                        ordinal: Some(-1),
                        weekday: WeekdayDto::Fr,
                    },
                ],
                by_month_day: vec![1, -1],
                by_month: vec![3],
                ..rule(FrequencyDto::Monthly)
            };
            assert_eq!(recurrence_dto(&recurrence_of(&dto).unwrap()), dto);
        }
        let counted = RecurrenceDto {
            count: Some(3),
            ..rule(FrequencyDto::Weekly)
        };
        assert_eq!(recurrence_dto(&recurrence_of(&counted).unwrap()), counted);
    }

    #[test]
    fn rule_values_are_not_bounded() {
        let wide = RecurrenceDto {
            count: Some(5000),
            interval: 1500,
            ..rule(FrequencyDto::Daily)
        };
        let r = recurrence_of(&wide).unwrap();
        assert_eq!((r.count, r.interval), (Some(5000), 1500));
        let mut d = dto();
        d.recurrence = Some(wide);
        fields_of(&d, |_| true).unwrap();
    }

    #[test]
    fn fields_are_trimmed_checked_and_round_trip() {
        let fields = fields_of(&dto(), |z| z == "Europe/Zurich").unwrap();
        assert_eq!(fields.summary.as_deref(), Some("Lunch"));
        assert_eq!(fields.description, None);
        assert_eq!(fields.attendees.len(), 1);
        let back = fields_dto(&fields);
        assert_eq!(back.end, "2026-12-01T13:00:00");
        assert_eq!(back.tzid.as_deref(), Some("Europe/Zurich"));
    }

    #[test]
    fn bad_fields_name_the_field() {
        let with = |f: fn(&mut EventFieldsDto)| {
            let mut d = dto();
            f(&mut d);
            fields_of(&d, |_| true).map(drop).unwrap_err().0
        };
        assert_eq!(with(|d| d.end = "2026-12-01T11:00:00".into()), "end");
        assert_eq!(with(|d| d.start = "tomorrow".into()), "start");
        assert_eq!(
            with(|d| d.attendees[0].email = "nobody".into()),
            "attendees"
        );
        assert_eq!(with(|d| d.alarms = vec![-5]), "alarms");
        assert_eq!(
            fields_of(&dto(), |_| false).map(drop).unwrap_err().0,
            "tzid"
        );
        let mut all_day = dto();
        all_day.all_day = true;
        all_day.start = "2026-12-01".into();
        all_day.end = "2026-12-01".into();
        assert_eq!(
            fields_of(&all_day, |_| true).map(drop).unwrap_err().0,
            "end"
        );
    }
}
