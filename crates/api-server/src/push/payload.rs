//! The notification payload (contract §6): minimal, text only, and small
//! enough that the padded ciphertext fits a few 256-byte buckets.

use tagmail_api_core::dto::AddressDto;
use tagmail_api_core::push_dto::{
    PUSH_PAYLOAD_VERSION, PushKindDto, PushPayloadDto, PushReminderDto, PushThreadDto,
};
use tagmail_api_core::{Arrival, ReminderPush};

use super::ece;

pub const MAX_FROM_CHARS: usize = 64;
pub const MAX_SUBJECT_CHARS: usize = 120;
/// JSON bytes before padding; larger is a bug. Threads that would exceed
/// it are left out of a new-mail push.
pub const MAX_JSON: usize = 2800;
const _: () = assert!(MAX_JSON <= ece::MAX_PLAINTEXT);
/// Threads a new-mail push lists at most.
pub const MAX_THREADS: usize = 4;
pub const INBOX_URL: &str = "/inbox";
pub const TEST_URL: &str = "/settings/notifications";
pub const CALENDAR_URL: &str = "/calendar";
const UNTITLED: &str = "Reminder";
const ELLIPSIS: char = '…';

/// At most `max` chars, ending in "…" when cut; control characters become
/// spaces so JSON escaping cannot inflate the size.
fn clip(text: &str, max: usize) -> String {
    let clean: String = text
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= max {
        return clean;
    }
    let mut cut: String = clean.chars().take(max - 1).collect();
    cut.push(ELLIPSIS);
    cut
}

fn sender(from: &AddressDto) -> String {
    let name = from.name.as_deref().map(str::trim).unwrap_or_default();
    clip(
        if name.is_empty() { &from.email } else { name },
        MAX_FROM_CHARS,
    )
}

fn thread(arrival: &Arrival, thread_id: i64) -> PushThreadDto {
    PushThreadDto {
        thread_id,
        message_id: arrival.message_id,
        account_id: arrival.account_id,
        from: arrival.from.as_ref().map(sender),
        subject: arrival
            .subject
            .as_deref()
            .map(|s| clip(s, MAX_SUBJECT_CHARS)),
    }
}

fn encoded_len(payload: &PushPayloadDto) -> usize {
    serde_json::to_vec(payload).map_or(usize::MAX, |json| json.len())
}

/// A push standing for `count` arrivals, described by the newest.
/// `threads` holds the newest arrival of the newest threads, newest first;
/// `total` counts the distinct threads plus the arrivals without a thread.
/// With `preview`, as many of `threads` as fit [`MAX_JSON`] are listed and
/// the rest of `total` is `unlisted`.
pub fn new_mail(
    newest: &Arrival,
    count: u32,
    threads: &[Arrival],
    total: u32,
    preview: bool,
) -> PushPayloadDto {
    let thread_url = newest.thread_id.filter(|_| preview && count == 1);
    let mut payload = PushPayloadDto {
        v: PUSH_PAYLOAD_VERSION,
        kind: PushKindDto::NewMail,
        account_id: Some(newest.account_id),
        count: Some(count),
        thread_id: newest.thread_id.filter(|_| preview),
        from: newest.from.as_ref().filter(|_| preview).map(sender),
        subject: newest
            .subject
            .as_deref()
            .filter(|_| preview)
            .map(|s| clip(s, MAX_SUBJECT_CHARS)),
        url: thread_url.map_or_else(|| INBOX_URL.to_owned(), |id| format!("/thread/{id}")),
        reminder: None,
        threads: None,
        unlisted: None,
    };
    if !preview {
        return payload;
    }
    let mut listed: Vec<PushThreadDto> = Vec::new();
    for arrival in threads.iter().take(MAX_THREADS) {
        let Some(id) = arrival.thread_id else {
            continue;
        };
        listed.push(thread(arrival, id));
        let candidate = PushPayloadDto {
            threads: Some(listed.clone()),
            unlisted: Some(total.saturating_sub(u32::try_from(listed.len()).unwrap_or(u32::MAX))),
            ..payload.clone()
        };
        if encoded_len(&candidate) > MAX_JSON {
            listed.pop();
            break;
        }
    }
    if !listed.is_empty() {
        let shown = u32::try_from(listed.len()).unwrap_or(u32::MAX);
        payload.unlisted = Some(total.saturating_sub(shown));
        payload.threads = Some(listed);
    }
    payload
}

/// "New mail" without account or count, after the dispatcher missed
/// arrivals and so knows neither.
pub fn unknown_new_mail() -> PushPayloadDto {
    PushPayloadDto {
        v: PUSH_PAYLOAD_VERSION,
        kind: PushKindDto::NewMail,
        account_id: None,
        count: None,
        thread_id: None,
        from: None,
        subject: None,
        url: INBOX_URL.to_owned(),
        reminder: None,
        threads: None,
        unlisted: None,
    }
}

pub fn test() -> PushPayloadDto {
    PushPayloadDto {
        v: PUSH_PAYLOAD_VERSION,
        kind: PushKindDto::Test,
        account_id: None,
        count: None,
        thread_id: None,
        from: None,
        subject: None,
        url: TEST_URL.to_owned(),
        reminder: None,
        threads: None,
        unlisted: None,
    }
}

/// Without `preview` the event's title stays off the lock screen.
pub fn reminder(due: &ReminderPush, preview: bool) -> PushPayloadDto {
    let title = due
        .title
        .as_deref()
        .filter(|_| preview)
        .map(|t| clip(t, MAX_SUBJECT_CHARS))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| UNTITLED.to_owned());
    PushPayloadDto {
        v: PUSH_PAYLOAD_VERSION,
        kind: PushKindDto::Reminder,
        account_id: Some(due.account_id),
        count: None,
        thread_id: None,
        from: None,
        subject: None,
        url: CALENDAR_URL.to_owned(),
        reminder: Some(PushReminderDto {
            title,
            start: due.start,
            tag: due.alarm_key.clone(),
            url: CALENDAR_URL.to_owned(),
        }),
        threads: None,
        unlisted: None,
    }
}

/// The plaintext to encrypt.
pub fn encode(payload: &PushPayloadDto) -> anyhow::Result<Vec<u8>> {
    let json = serde_json::to_vec(payload)?;
    anyhow::ensure!(
        json.len() <= MAX_JSON,
        "push payload of {} bytes",
        json.len()
    );
    Ok(json)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::{Value, json};
    use tagmail_api_core::dto::AddressDto;

    use super::*;

    fn arrival(name: Option<&str>, subject: &str) -> Arrival {
        Arrival {
            account_id: 1,
            message_id: 9,
            thread_id: Some(4711),
            from: Some(AddressDto {
                name: name.map(str::to_owned),
                email: "alice@example.com".into(),
            }),
            subject: Some(subject.into()),
            date: 0,
        }
    }

    fn in_thread(thread_id: i64, message_id: i64, name: &str, subject: &str, date: i64) -> Arrival {
        Arrival {
            account_id: 1,
            message_id,
            thread_id: Some(thread_id),
            from: Some(AddressDto {
                name: Some(name.into()),
                email: format!("{}@example.org", name.to_lowercase()),
            }),
            subject: Some(subject.into()),
            date,
        }
    }

    /// One arrival, as the dispatcher hands it over.
    fn single(a: &Arrival, preview: bool) -> PushPayloadDto {
        new_mail(a, 1, std::slice::from_ref(a), 1, preview)
    }

    fn value(p: &PushPayloadDto) -> Value {
        serde_json::from_slice(&encode(p).unwrap()).unwrap()
    }

    #[test]
    fn single_arrival_links_its_thread() {
        let p = single(&arrival(Some("Alice Example"), "Lunch?"), true);
        assert_eq!(
            value(&p),
            json!({"v": 1, "kind": "newMail", "accountId": 1, "count": 1, "threadId": 4711,
                   "from": "Alice Example", "subject": "Lunch?", "url": "/thread/4711",
                   "threads": [{"threadId": 4711, "messageId": 9, "accountId": 1,
                                "from": "Alice Example", "subject": "Lunch?"}],
                   "unlisted": 0})
        );
    }

    #[test]
    fn several_arrivals_open_the_inbox() {
        let a = arrival(None, "Lunch?");
        let p = new_mail(&a, 5, std::slice::from_ref(&a), 1, true);
        assert_eq!(p.url, INBOX_URL);
        assert_eq!(p.count, Some(5));
        assert_eq!(p.from.as_deref(), Some("alice@example.com"));
        assert_eq!(
            p.threads.unwrap()[0].from.as_deref(),
            Some("alice@example.com")
        );
    }

    #[test]
    fn without_preview_sender_subject_and_threads_are_omitted() {
        let p = single(&arrival(Some("Alice"), "Secret"), false);
        assert_eq!(
            value(&p),
            json!({"v": 1, "kind": "newMail", "accountId": 1, "count": 1, "url": "/inbox"})
        );
    }

    #[test]
    fn threads_keep_their_order_and_the_rest_is_unlisted() {
        let threads: Vec<Arrival> = (1..=3)
            .rev()
            .map(|t| in_thread(t, t * 10, &format!("S{t}"), "Hi", t))
            .collect();
        let p = new_mail(&threads[0], 5, &threads, 4, true);
        let ids: Vec<i64> = p.threads.unwrap().iter().map(|t| t.thread_id).collect();
        assert_eq!(ids, [3, 2, 1]);
        assert_eq!(p.unlisted, Some(1));
    }

    #[test]
    fn at_most_max_threads_are_listed() {
        let threads: Vec<Arrival> = (1..=6).map(|t| in_thread(t, t, "S", "Hi", 0)).collect();
        let p = new_mail(&threads[0], 6, &threads, 6, true);
        assert_eq!(p.threads.unwrap().len(), MAX_THREADS);
        assert_eq!(p.unlisted, Some(2));
    }

    #[test]
    fn only_threadless_arrivals_give_no_thread_list() {
        let mut a = arrival(Some("Alice"), "Hi");
        a.thread_id = None;
        let p = new_mail(&a, 2, &[], 2, true);
        assert_eq!((p.threads, p.unlisted), (None, None));
        assert_eq!(p.url, INBOX_URL);
    }

    #[test]
    fn long_texts_are_cut_at_char_boundaries() {
        let name = "é".repeat(100);
        let subject = format!("{}\u{0}tail", "😀".repeat(200));
        let p = single(&arrival(Some(&name), &subject), true);
        let from = p.from.unwrap();
        assert_eq!(from.chars().count(), MAX_FROM_CHARS);
        assert!(from.ends_with(ELLIPSIS));
        let subject = p.subject.unwrap();
        assert_eq!(subject.chars().count(), MAX_SUBJECT_CHARS);
        assert!(subject.ends_with(ELLIPSIS));
        let thread = &p.threads.unwrap()[0];
        assert_eq!(thread.from.as_deref(), Some(from.as_str()));
        assert_eq!(thread.subject.as_deref(), Some(subject.as_str()));
        assert_eq!(clip(" short ", MAX_FROM_CHARS), "short");
        assert_eq!(clip("a\u{7}b", MAX_FROM_CHARS), "a b");
    }

    #[test]
    fn worst_case_payload_fits_the_budget() {
        // Every char is a 4-byte emoji or a `"` escaped to 2 bytes.
        let worst = "😀\"".repeat(500);
        let threads: Vec<Arrival> = (0..4)
            .map(|i| Arrival {
                account_id: i64::MAX,
                message_id: i64::MAX - i,
                thread_id: Some(i64::MAX - i),
                from: Some(AddressDto {
                    name: Some(worst.clone()),
                    email: "x@example.org".into(),
                }),
                subject: Some(worst.clone()),
                date: 0,
            })
            .collect();
        let p = new_mail(&threads[0], u32::MAX, &threads, 4, true);
        let json = encode(&p).unwrap();
        assert!(json.len() <= MAX_JSON, "{}", json.len());
        // Measured: 3 of the 4 threads fit, at 2745 bytes.
        let listed = p.threads.map_or(0, |t| t.len());
        assert!(listed >= 1);
        assert_eq!(listed + p.unlisted.unwrap() as usize, threads.len());
    }

    #[test]
    fn test_and_unknown_new_mail_payloads() {
        assert_eq!(
            value(&test()),
            json!({"v": 1, "kind": "test", "url": "/settings/notifications"})
        );
        assert_eq!(
            value(&unknown_new_mail()),
            json!({"v": 1, "kind": "newMail", "url": "/inbox"})
        );
    }

    /// The payloads of `test/push-payloads/`, which the Android app's tests
    /// parse too.
    fn fixtures() -> Vec<(&'static str, PushPayloadDto)> {
        let carol = in_thread(103, 3003, "Carol", "Re: Plans", 300);
        let bob = in_thread(102, 2002, "Bob", "Invoice", 200);
        let alice = in_thread(101, 1001, "Alice", "Lunch?", 100);
        let three = [carol.clone(), bob, alice];
        let many: Vec<Arrival> = (1..=4)
            .rev()
            .map(|t| in_thread(200 + t, 5000 + t, &format!("Sender{t}"), "Update", t))
            .collect();
        let due = ReminderPush {
            alarm_key: "alarm-1".into(),
            account_id: 1,
            title: Some("Dentist".into()),
            start: 1_800_000_000,
            fire_at: 1_799_999_100,
            sessions: Vec::new(),
        };
        let old = PushPayloadDto {
            v: PUSH_PAYLOAD_VERSION,
            kind: PushKindDto::NewMail,
            account_id: Some(1),
            count: Some(1),
            thread_id: Some(4711),
            from: Some("Alice Example".into()),
            subject: Some("Lunch?".into()),
            url: "/thread/4711".into(),
            reminder: None,
            threads: None,
            unlisted: None,
        };
        vec![
            ("three-threads", new_mail(&carol, 3, &three, 3, true)),
            // 6 threads and one arrival without a thread: 4 listed.
            ("unlisted", new_mail(&many[0], 8, &many, 7, true)),
            ("no-preview", new_mail(&carol, 3, &three, 3, false)),
            ("test", test()),
            ("reminder", reminder(&due, true)),
            ("old-v1-single", old),
        ]
    }

    /// `UPDATE_PUSH_FIXTURES=1` rewrites the files from the builders.
    #[test]
    fn payloads_match_the_golden_fixtures() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test/push-payloads");
        let update = std::env::var_os("UPDATE_PUSH_FIXTURES").is_some();
        for (name, payload) in fixtures() {
            let path = dir.join(format!("{name}.json"));
            let encoded: Value = value(&payload);
            if update {
                let pretty = serde_json::to_string_pretty(&encoded).unwrap() + "\n";
                std::fs::write(&path, pretty).unwrap();
            }
            let file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|e| {
                panic!("{}: {e}", path.display());
            }))
            .unwrap();
            assert_eq!(encoded, file, "{name}");
        }
    }
}
