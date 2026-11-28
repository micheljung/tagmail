use calcard::common::timezone::Tz;
use chrono::{TimeZone, Timelike};
use proptest::prelude::*;
use tagmail_calendar::{parse, split};
use time::{Duration, OffsetDateTime, macros::datetime};

const DAY: i64 = 86_400;
const CAP: usize = 1000;

fn object(start: &str, rule: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:p\r\n\
         DTSTAMP:20261101T120000Z\r\nDTSTART{start}\r\nDURATION:PT30M\r\n\
         RRULE:{rule}\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn utc(t: OffsetDateTime) -> String {
    format!(
        "{:04}{:02}{:02}T{:02}{:02}00Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute()
    )
}

fn starts(ics: &str) -> Vec<OffsetDateTime> {
    let far = datetime!(2025-01-01 0:00 UTC)..datetime!(2032-01-01 0:00 UTC);
    parse(ics.as_bytes())
        .unwrap()
        .occurrences(far)
        .iter()
        .map(|o| o.start)
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn daily_series_keep_their_wall_clock_across_dst(
        day in 0i64..1500,
        hour in (0u32..24).prop_filter("02:00 is skipped in spring", |h| *h != 2),
        minute in 0u32..60,
        count in 1u32..120,
    ) {
        let first = datetime!(2026-01-01 0:00 UTC) + Duration::days(day);
        let start = format!(
            ";TZID=Europe/Zurich:{:04}{:02}{:02}T{hour:02}{minute:02}00",
            first.year(),
            u8::from(first.month()),
            first.day()
        );
        let found = starts(&object(&start, &format!("FREQ=DAILY;COUNT={count}"), ""));
        prop_assert_eq!(found.len(), count as usize);
        let Ok(Tz::Tz(zone)) = "Europe/Zurich".parse::<Tz>() else {
            panic!("a known zone");
        };
        for (i, t) in found.iter().enumerate() {
            let local = zone.timestamp_opt(t.unix_timestamp(), 0).unwrap();
            prop_assert_eq!((local.hour(), local.minute()), (hour, minute));
            let days = (local.date_naive() - chrono::NaiveDate::from_ymd_opt(first.year(), u32::from(u8::from(first.month())), u32::from(first.day())).unwrap()).num_days();
            prop_assert_eq!(days, i as i64);
        }
    }

    #[test]
    fn exdates_remove_and_rdates_add_instances(
        count in 1usize..40,
        excluded in proptest::collection::btree_set(0usize..40, 0..10),
        added in proptest::collection::btree_set(1i64..280, 0..6),
    ) {
        let first = datetime!(2026-12-01 9:00 UTC);
        let week = |i: usize| first + Duration::weeks(i as i64);
        let excluded: Vec<usize> = excluded.into_iter().filter(|i| *i < count).collect();
        let added: Vec<OffsetDateTime> = added
            .into_iter()
            .filter(|d| d % 7 != 0)
            .map(|d| first + Duration::days(d) + Duration::hours(3))
            .collect();
        let mut extra = String::new();
        if !excluded.is_empty() {
            let list: Vec<String> = excluded.iter().map(|i| utc(week(*i))).collect();
            extra += &format!("EXDATE:{}\r\n", list.join(","));
        }
        if !added.is_empty() {
            let list: Vec<String> = added.iter().map(|t| utc(*t)).collect();
            extra += &format!("RDATE:{}\r\n", list.join(","));
        }
        let ics = object(&format!(":{}", utc(first)), &format!("FREQ=WEEKLY;COUNT={count}"), &extra);
        let mut wanted: Vec<OffsetDateTime> = (0..count)
            .filter(|i| !excluded.contains(i))
            .map(week)
            .chain(added)
            .collect();
        wanted.sort();
        prop_assert_eq!(starts(&ics), wanted);
    }

    #[test]
    fn an_endless_dense_rule_stops_at_the_instance_cap(minutes in 1u32..30) {
        let ics = object(
            ":20260101T000000Z",
            &format!("FREQ=MINUTELY;INTERVAL={minutes}"),
            "",
        );
        let window = datetime!(2026-01-01 0:00 UTC)..datetime!(2026-01-01 0:00 UTC) + Duration::seconds(DAY * 30);
        let expansion = parse(ics.as_bytes()).unwrap().expand(window);
        prop_assert_eq!(expansion.occurrences.len(), CAP);
    }

    #[test]
    fn a_split_keeps_every_occurrence(
        count in 2u32..60,
        at in 1u32..59,
        excluded in proptest::collection::btree_set(0u32..60, 0..6),
    ) {
        let at = at % count;
        prop_assume!(at > 0 && !excluded.contains(&at));
        let wall = |i: u32| {
            let t = datetime!(2026-10-20 10:00 UTC) + Duration::days(i64::from(i));
            format!("TZID=Europe/Zurich:{}", &utc(t)[..15])
        };
        let extra: String = excluded
            .iter()
            .filter(|i| **i < count)
            .map(|i| format!("EXDATE;{}\r\n", wall(*i)))
            .collect();
        let ics = object(&format!(";{}", wall(0)), &format!("FREQ=DAILY;COUNT={count}"), &extra);
        let whole = starts(&ics);
        let (original, rest) = split(ics.as_bytes(), &wall(at), "q", &[], true, datetime!(2026-11-28 12:00 UTC)).unwrap();
        let mut both = starts(&original.ics);
        both.extend(starts(&rest));
        both.sort();
        prop_assert_eq!(both, whole);
    }
}
