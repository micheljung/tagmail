//! A small vCard (RFC 6350 / RFC 2426) reader and a vCard 3.0 writer for
//! contact import and export: `FN`, `N`, `EMAIL`, `TEL`, `ADR`, `ORG`,
//! `TITLE`, `NOTE`, `BDAY` and `UID`, with line folding and text escaping.
//! Everything else (photos, groups, `QUOTED-PRINTABLE`) is ignored.

/// One typed value, e.g. an email with the label `work`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Typed {
    pub value: String,
    pub label: Option<String>,
}

/// The supported properties of one vCard. Text is unescaped; empty values
/// are `None` or absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Card {
    pub uid: Option<String>,
    /// `FN`.
    pub formatted_name: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub note: Option<String>,
    /// `YYYY-MM-DD`, or `--MM-DD` without a year.
    pub birthday: Option<String>,
    pub emails: Vec<Typed>,
    pub phones: Vec<Typed>,
    /// Free text; structured `ADR` components are joined with `, `.
    pub addresses: Vec<Typed>,
}

/// Longest serialized line in octets, CRLF excluded (RFC 6350 §3.2).
const FOLD_AT: usize = 75;

/// `TYPE` values that describe the value's form, not its purpose.
const NOT_LABELS: [&str; 6] = ["pref", "internet", "x400", "voice", "text", "uri"];

/// Splits `s` at unescaped `sep`, leaving escapes in place.
fn split_unescaped(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == sep {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            c => out.push(c),
        }
    }
    out
}

/// Trimmed, with control characters other than newlines dropped; `None`
/// when empty.
fn clean(s: &str) -> Option<String> {
    let s: String = s
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// Lines with folding undone; continuation lines start with a space or tab.
fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(raw.to_owned()),
        }
    }
    lines
}

/// One content line: upper-case name without group, parameters as
/// (upper-case name, values), and the raw value.
struct Line<'a> {
    name: String,
    params: Vec<(String, Vec<String>)>,
    value: &'a str,
}

/// Index of the `:` that ends the name and parameters, outside quotes.
fn value_start(line: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some(i),
            _ => {}
        }
    }
    None
}

/// Splits at `sep` outside double quotes.
fn split_unquoted(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        if c == '"' {
            quoted = !quoted;
        } else if c == sep && !quoted {
            parts.push(&s[start..i]);
            start = i + 1;
        }
    }
    parts.push(&s[start..]);
    parts
}

fn parse_line(line: &str) -> Option<Line<'_>> {
    let colon = value_start(line)?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut parts = split_unquoted(head, ';').into_iter();
    let name = parts.next()?;
    let name = name.rsplit_once('.').map_or(name, |(_, n)| n);
    let params = parts
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (
                k.trim().to_ascii_uppercase(),
                split_unquoted(v, ',')
                    .into_iter()
                    .map(|v| v.trim().trim_matches('"').to_owned())
                    .collect(),
            ),
            // vCard 2.1 bare type, e.g. `TEL;WORK;VOICE:`.
            None => ("TYPE".to_owned(), vec![p.trim().to_owned()]),
        })
        .collect();
    Some(Line {
        name: name.trim().to_ascii_uppercase(),
        params,
        value,
    })
}

/// The first `TYPE` that names a purpose; all-caps types (`WORK`) are
/// lowered, others keep their case.
fn label(params: &[(String, Vec<String>)]) -> Option<String> {
    params
        .iter()
        .filter(|(k, _)| k == "TYPE")
        .flat_map(|(_, v)| v.iter().flat_map(|v| v.split(',')))
        .filter_map(clean)
        .find(|t| !NOT_LABELS.iter().any(|n| n.eq_ignore_ascii_case(t)))
        .map(|t| {
            if t.chars().any(char::is_lowercase) {
                t
            } else {
                t.to_lowercase()
            }
        })
}

fn is_date(y: &str, m: &str, d: &str) -> bool {
    let num = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
    if !(num(y, 4) || y.is_empty()) || !num(m, 2) || !num(d, 2) {
        return false;
    }
    let (m, d): (u8, u8) = (m.parse().unwrap_or(0), d.parse().unwrap_or(0));
    // Without a year, February 29 is allowed.
    let leap = y.parse::<u32>().map_or(true, |y| {
        y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400))
    });
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&d)
}

/// `YYYY-MM-DD`, `YYYYMMDD`, `--MMDD` or `--MM-DD`, optionally with a time,
/// as `YYYY-MM-DD` or `--MM-DD`.
pub fn normalize_birthday(value: &str) -> Option<String> {
    let date = value.trim().split('T').next()?;
    let (year, rest) = match date.strip_prefix("--") {
        Some(rest) => ("", rest),
        None if date.len() >= 4 && date.is_char_boundary(4) => {
            let (y, r) = date.split_at(4);
            (y, r.strip_prefix('-').unwrap_or(r))
        }
        None => return None,
    };
    let (m, d) = match rest.split_once('-') {
        Some(md) => md,
        None if rest.len() == 4 && rest.is_char_boundary(2) => rest.split_at(2),
        None => return None,
    };
    if !is_date(year, m, d) {
        return None;
    }
    Some(if year.is_empty() {
        format!("--{m}-{d}")
    } else {
        format!("{year}-{m}-{d}")
    })
}

fn apply(card: &mut Card, line: &Line<'_>) {
    let text = || clean(&unescape(line.value));
    let typed = |value: Option<String>| {
        value.map(|value| Typed {
            value,
            label: label(&line.params),
        })
    };
    match line.name.as_str() {
        "UID" => card.uid = text(),
        "FN" => card.formatted_name = text(),
        "N" => {
            let parts = split_unescaped(line.value, ';');
            card.family = parts.first().and_then(|p| clean(&unescape(p)));
            card.given = parts.get(1).and_then(|p| clean(&unescape(p)));
        }
        "ORG" => {
            let units: Vec<String> = split_unescaped(line.value, ';')
                .into_iter()
                .filter_map(|p| clean(&unescape(p)))
                .collect();
            card.org = clean(&units.join(", "));
        }
        "TITLE" => card.title = text(),
        "NOTE" => card.note = text(),
        "BDAY" => card.birthday = normalize_birthday(line.value),
        "EMAIL" => card.emails.extend(typed(text())),
        "TEL" => card.phones.extend(typed(clean(&unescape(
            line.value.trim_start_matches("tel:"),
        )))),
        "ADR" => {
            let parts: Vec<String> = split_unescaped(line.value, ';')
                .into_iter()
                .filter_map(|p| clean(&unescape(p)))
                .collect();
            card.addresses.extend(typed(clean(&parts.join(", "))));
        }
        _ => {}
    }
}

/// Every complete `BEGIN:VCARD` … `END:VCARD` in `text`; lines outside a
/// card, unknown properties and an unterminated last card are skipped.
/// Never fails: a file without cards yields none.
pub fn parse(text: &str) -> Vec<Card> {
    let mut cards = Vec::new();
    let mut current: Option<Card> = None;
    let mut depth = 0usize;
    for raw in unfold(text) {
        let Some(line) = parse_line(&raw) else {
            continue;
        };
        let value = line.value.trim();
        match line.name.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VCARD") => {
                if current.is_none() {
                    current = Some(Card::default());
                } else {
                    // A nested card (vCard 2.1 AGENT) is not a contact.
                    depth += 1;
                }
            }
            "END" if value.eq_ignore_ascii_case("VCARD") => {
                if depth > 0 {
                    depth -= 1;
                } else if let Some(card) = current.take() {
                    cards.push(card);
                }
            }
            _ => {
                if let Some(card) = current.as_mut().filter(|_| depth == 0) {
                    apply(card, &line);
                }
            }
        }
    }
    cards
}

/// Appends `line` folded at [`FOLD_AT`] octets on character boundaries,
/// with CRLF.
fn push_folded(out: &mut String, line: &str) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > FOLD_AT {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

/// `;TYPE=<label>`, quoted when the label is not a plain token.
fn type_param(label: Option<&str>) -> String {
    let Some(label) = label else {
        return String::new();
    };
    // A comma would split the label into several types.
    let label: String = label
        .chars()
        .filter(|c| *c != '"' && !c.is_control())
        .map(|c| if c == ',' { ' ' } else { c })
        .collect();
    let label = label.trim();
    if label.is_empty() {
        String::new()
    } else if label
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        format!(";TYPE={label}")
    } else {
        format!(";TYPE=\"{label}\"")
    }
}

/// `card` as vCard 3.0 with CRLF line ends. `FN` and `N` are required in
/// 3.0, so they are written even when empty.
pub fn serialize_card(card: &Card, out: &mut String) {
    let mut line = |s: String| push_folded(out, &s);
    line("BEGIN:VCARD".to_owned());
    line("VERSION:3.0".to_owned());
    if let Some(uid) = &card.uid {
        line(format!("UID:{}", escape(uid)));
    }
    line(format!(
        "FN:{}",
        escape(card.formatted_name.as_deref().unwrap_or(""))
    ));
    line(format!(
        "N:{};{};;;",
        escape(card.family.as_deref().unwrap_or("")),
        escape(card.given.as_deref().unwrap_or(""))
    ));
    if let Some(org) = &card.org {
        line(format!("ORG:{}", escape(org)));
    }
    if let Some(title) = &card.title {
        line(format!("TITLE:{}", escape(title)));
    }
    for e in &card.emails {
        line(format!(
            "EMAIL;TYPE=INTERNET{}:{}",
            type_param(e.label.as_deref()),
            escape(&e.value)
        ));
    }
    for t in &card.phones {
        line(format!(
            "TEL{}:{}",
            type_param(t.label.as_deref()),
            escape(&t.value)
        ));
    }
    for a in &card.addresses {
        line(format!(
            "ADR{}:;;{};;;;",
            type_param(a.label.as_deref()),
            escape(&a.value)
        ));
    }
    if let Some(bday) = &card.birthday {
        line(format!("BDAY:{bday}"));
    }
    if let Some(note) = &card.note {
        line(format!("NOTE:{}", escape(note)));
    }
    line("END:VCARD".to_owned());
}

/// All `cards` as one vCard 3.0 file.
pub fn serialize(cards: &[Card]) -> String {
    let mut out = String::new();
    for card in cards {
        serialize_card(card, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn typed(value: &str, label: Option<&str>) -> Typed {
        Typed {
            value: value.to_owned(),
            label: label.map(str::to_owned),
        }
    }

    fn full() -> Card {
        Card {
            uid: Some("urn:uuid:4b5c".to_owned()),
            formatted_name: Some("Ada Lovelace".to_owned()),
            given: Some("Ada".to_owned()),
            family: Some("Lovelace".to_owned()),
            org: Some("Analytical Engines, Ltd.".to_owned()),
            title: Some("Countess; Mathematician".to_owned()),
            note: Some("Line one\nLine two \\ with backslash".to_owned()),
            birthday: Some("1815-12-10".to_owned()),
            emails: vec![
                typed("ada@example.com", Some("work")),
                typed("ada@home.example", None),
            ],
            phones: vec![typed("+44 20 7946 0000", Some("cell"))],
            addresses: vec![typed("12 St James's Square, London", Some("my place"))],
        }
    }

    #[test]
    fn round_trips_every_supported_field() {
        let card = full();
        let text = serialize(std::slice::from_ref(&card));
        assert_eq!(parse(&text), vec![card]);
    }

    #[test]
    fn writes_vcard_3_with_crlf_and_escapes() {
        let text = serialize(&[full()]);
        assert!(text.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"), "{text}");
        assert!(text.ends_with("END:VCARD\r\n"));
        assert!(
            text.contains("TITLE:Countess\\; Mathematician\r\n"),
            "{text}"
        );
        assert!(
            text.contains("ORG:Analytical Engines\\, Ltd.\r\n"),
            "{text}"
        );
        assert!(text.contains("NOTE:Line one\\nLine two \\\\ with backslash\r\n"));
        assert!(text.contains("EMAIL;TYPE=INTERNET;TYPE=work:ada@example.com\r\n"));
        assert!(text.contains("ADR;TYPE=\"my place\":;;12 St James's Square\\, London;;;;"));
        assert!(text.contains("N:Lovelace;Ada;;;\r\n"));
    }

    #[test]
    fn folds_long_lines_on_char_boundaries() {
        let card = Card {
            note: Some("ä".repeat(100)),
            ..Card::default()
        };
        let text = serialize(std::slice::from_ref(&card));
        for line in text.split("\r\n") {
            assert!(line.len() <= FOLD_AT, "{} octets: {line}", line.len());
        }
        assert_eq!(parse(&text), vec![card]);
    }

    #[test]
    fn reads_other_clients_cards() {
        let text = "BEGIN:VCARD\n\
            VERSION:2.1\n\
            N:Doe;John;Q.;Mr.;Jr.\n\
            FN:John Doe\n\
            TEL;WORK;VOICE:(111) 555-1212\n\
            item1.EMAIL;type=INTERNET;type=HOME;type=pref:john@example.org\n\
            ADR;TYPE=WORK:;;100 Waters Edge;Baytown;LA;30314;United States of America\n\
            ORG:Example Corp;Research\n\
            BDAY:19700101\n\
            PHOTO;ENCODING=b;TYPE=JPEG:AAAA\n\
            X-CUSTOM:ignored\n\
            END:VCARD\n\
            BEGIN:VCARD\r\n\
            VERSION:4.0\r\n\
            FN:Jane\r\n\
            TEL;VALUE=uri;TYPE=\"voice,cell\":tel:+1-555-555-5555\r\n\
            BDAY:--0415\r\n\
            EMAIL:jane@\r\n \
            example.com\r\n\
            END:VCARD\r\n";
        let cards = parse(text);
        assert_eq!(cards.len(), 2);
        let john = &cards[0];
        assert_eq!(john.formatted_name.as_deref(), Some("John Doe"));
        assert_eq!(john.family.as_deref(), Some("Doe"));
        assert_eq!(john.given.as_deref(), Some("John"));
        assert_eq!(john.phones, [typed("(111) 555-1212", Some("work"))]);
        assert_eq!(john.emails, [typed("john@example.org", Some("home"))]);
        assert_eq!(
            john.addresses,
            [typed(
                "100 Waters Edge, Baytown, LA, 30314, United States of America",
                Some("work")
            )]
        );
        assert_eq!(john.org.as_deref(), Some("Example Corp, Research"));
        assert_eq!(john.birthday.as_deref(), Some("1970-01-01"));
        let jane = &cards[1];
        assert_eq!(jane.phones, [typed("+1-555-555-5555", Some("cell"))]);
        assert_eq!(jane.birthday.as_deref(), Some("--04-15"));
        assert_eq!(jane.emails, [typed("jane@example.com", None)]);
    }

    #[test]
    fn normalizes_birthdays() {
        for (input, want) in [
            ("1815-12-10", Some("1815-12-10")),
            ("18151210", Some("1815-12-10")),
            ("1815-12-10T00:00:00Z", Some("1815-12-10")),
            ("--1210", Some("--12-10")),
            ("--12-10", Some("--12-10")),
            ("1815-13-10", None),
            ("1815-12-32", None),
            ("1815-04-31", None),
            ("1815-04-30", Some("1815-04-30")),
            ("2023-02-29", None),
            ("2024-02-29", Some("2024-02-29")),
            ("1900-02-29", None),
            ("2000-02-29", Some("2000-02-29")),
            ("--0229", Some("--02-29")),
            ("--02-30", None),
            ("1815-00-10", None),
            ("1815-12-00", None),
            ("abcd-ef-gh", None),
            ("", None),
            ("ä", None),
            ("--ä", None),
            ("2020ää", None),
        ] {
            assert_eq!(normalize_birthday(input).as_deref(), want, "{input:?}");
        }
    }

    #[test]
    fn skips_garbage_and_unterminated_cards() {
        assert!(parse("").is_empty());
        assert!(parse("not a vcard at all").is_empty());
        assert!(parse("BEGIN:VCARD\nFN:Cut off\n").is_empty());
        assert!(parse("END:VCARD\nFN:x\nEND:VCARD").is_empty());
        let nested = "BEGIN:VCARD\nFN:Outer\nAGENT:\nBEGIN:VCARD\nFN:Inner\nEND:VCARD\n\
                      EMAIL:o@example.com\nEND:VCARD\n";
        let cards = parse(nested);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].formatted_name.as_deref(), Some("Outer"));
        assert_eq!(cards[0].emails.len(), 1);
    }

    #[test]
    fn drops_control_characters_and_empty_values() {
        let cards = parse("BEGIN:VCARD\nFN:\u{7}Bell\u{0}\nTITLE:   \nEMAIL:\nEND:VCARD\n");
        assert_eq!(cards[0].formatted_name.as_deref(), Some("Bell"));
        assert_eq!(cards[0].title, None);
        assert!(cards[0].emails.is_empty());
    }

    proptest! {
        #[test]
        fn parse_never_panics(text in "\\PC{0,400}") {
            let _ = parse(&text);
        }

        #[test]
        fn parse_never_panics_on_vcard_shaped_input(
            lines in proptest::collection::vec(
                "(BEGIN|END|FN|N|EMAIL|TEL|ADR|ORG|BDAY|NOTE|item1\\.TEL)(;[A-Z=\",;]{0,8})?:[\\PC\\\\;,]{0,30}",
                0..20,
            )
        ) {
            let text = format!("BEGIN:VCARD\n{}\nEND:VCARD\n", lines.join("\n"));
            let _ = parse(&text);
        }

        #[test]
        fn text_values_round_trip(note in "[\\PC\n]{1,200}", name in "\\PC{1,80}") {
            let card = Card {
                formatted_name: clean(&name),
                note: clean(&note),
                ..Card::default()
            };
            let parsed = parse(&serialize(std::slice::from_ref(&card)));
            prop_assert_eq!(parsed, vec![card]);
        }
    }
}
