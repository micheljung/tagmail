//! A small vCard (RFC 6350 / RFC 2426) reader and a vCard 3.0 writer for
//! contacts: `FN`, `N`, `EMAIL`, `TEL`, `ADR`, `ORG`, `TITLE`, `NOTE`,
//! `BDAY`, `UID` and the favorite mark [`FAVORITE`], with line folding and
//! text escaping. Everything else (photos, groups, `QUOTED-PRINTABLE`) is
//! not modelled; [`patch`] edits a server's card without losing it.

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
    /// `X-TAGMAIL-FAVORITE:1`; vCard has no standard favorite.
    pub favorite: bool,
}

/// The property that marks a favorite contact; other clients keep it as
/// an unknown extension.
pub const FAVORITE: &str = "X-TAGMAIL-FAVORITE";

/// The properties [`Card`] models; [`patch`] rewrites only these.
const MANAGED: [&str; 11] = [
    "UID", "FN", "N", "EMAIL", "TEL", "ADR", "ORG", "TITLE", "NOTE", "BDAY", FAVORITE,
];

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
        FAVORITE => {
            card.favorite =
                matches!(line.value.trim(), "1") || line.value.trim().eq_ignore_ascii_case("true")
        }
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

fn n_line(card: &Card, rest: &[&str]) -> String {
    let mut parts = vec![
        escape(card.family.as_deref().unwrap_or("")),
        escape(card.given.as_deref().unwrap_or("")),
    ];
    parts.extend(rest.iter().map(|p| (*p).to_owned()));
    parts.resize(5, String::new());
    format!("N:{}", parts.join(";"))
}

/// `ORG` of `card.org`. When it still ends with the organizational units
/// `rest` (2nd to last component of the `ORG` being replaced) as reading
/// joined them, they keep their own components and spelling.
fn org_lines(card: &Card, rest: &[&str]) -> Vec<String> {
    let Some(org) = &card.org else {
        return Vec::new();
    };
    let units: Vec<String> = rest.iter().filter_map(|p| clean(&unescape(p))).collect();
    if !units.is_empty() {
        let suffix = format!(", {}", units.join(", "));
        if let Some(head) = org.strip_suffix(&suffix).filter(|h| !h.trim().is_empty()) {
            return vec![format!("ORG:{};{}", escape(head), rest.join(";"))];
        }
    }
    vec![format!("ORG:{}", escape(org))]
}

fn email_line(e: &Typed) -> String {
    format!(
        "EMAIL;TYPE=INTERNET{}:{}",
        type_param(e.label.as_deref()),
        escape(&e.value)
    )
}

fn tel_line(t: &Typed) -> String {
    format!("TEL{}:{}", type_param(t.label.as_deref()), escape(&t.value))
}

fn adr_line(a: &Typed) -> String {
    format!(
        "ADR{}:;;{};;;;",
        type_param(a.label.as_deref()),
        escape(&a.value)
    )
}

/// The content lines of one modelled singleton property, empty when the
/// card has no value for it. `FN` and `N` are required in 3.0, so they
/// are written even when empty.
fn single_lines(card: &Card, name: &str, n_rest: &[&str]) -> Vec<String> {
    let text = |prop: &str, value: &Option<String>| {
        value
            .iter()
            .map(|v| format!("{prop}:{}", escape(v)))
            .collect()
    };
    match name {
        "UID" => text("UID", &card.uid),
        "FN" => vec![format!(
            "FN:{}",
            escape(card.formatted_name.as_deref().unwrap_or(""))
        )],
        "N" => vec![n_line(card, n_rest)],
        "ORG" => org_lines(card, n_rest),
        "TITLE" => text("TITLE", &card.title),
        "BDAY" => card.birthday.iter().map(|b| format!("BDAY:{b}")).collect(),
        "NOTE" => text("NOTE", &card.note),
        FAVORITE => {
            if card.favorite {
                vec![format!("{FAVORITE}:1")]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

/// `card` as vCard 3.0 with CRLF line ends.
pub fn serialize_card(card: &Card, out: &mut String) {
    let mut lines = vec!["BEGIN:VCARD".to_owned(), "VERSION:3.0".to_owned()];
    for name in ["UID", "FN", "N", "ORG", "TITLE"] {
        lines.extend(single_lines(card, name, &[]));
    }
    lines.extend(card.emails.iter().map(email_line));
    lines.extend(card.phones.iter().map(tel_line));
    lines.extend(card.addresses.iter().map(adr_line));
    for name in ["BDAY", "NOTE", FAVORITE] {
        lines.extend(single_lines(card, name, &[]));
    }
    lines.push("END:VCARD".to_owned());
    for line in lines {
        push_folded(out, &line);
    }
}

/// The group of a content line (`item1` of `item1.EMAIL:…`), upper case.
fn group_of(line: &str) -> Option<String> {
    let head = &line[..value_start(line)?];
    let name = split_unquoted(head, ';').into_iter().next()?;
    name.rsplit_once('.')
        .map(|(group, _)| group.trim().to_ascii_uppercase())
}

/// What one content line contributes to a card.
fn line_card(line: &Line<'_>) -> Card {
    let mut card = Card::default();
    apply(&mut card, line);
    card
}

/// The values of a list property in `card`.
fn list<'a>(card: &'a Card, name: &str) -> &'a [Typed] {
    match name {
        "EMAIL" => &card.emails,
        "TEL" => &card.phones,
        "ADR" => &card.addresses,
        _ => &[],
    }
}

/// Whether `a` and `b` agree on the singleton property `name`.
fn same_single(a: &Card, b: &Card, name: &str) -> bool {
    match name {
        "UID" => a.uid == b.uid,
        "FN" => a.formatted_name == b.formatted_name,
        "N" => a.given == b.given && a.family == b.family,
        "ORG" => a.org == b.org,
        "TITLE" => a.title == b.title,
        "NOTE" => a.note == b.note,
        "BDAY" => a.birthday == b.birthday,
        FAVORITE => a.favorite == b.favorite,
        _ => true,
    }
}

/// `raw` (the first vCard in it) edited to hold `card`'s modelled
/// properties. Lines of properties that did not change are kept as they
/// are, as is everything [`Card`] does not model: `PHOTO`, `X-` extensions,
/// group labels, `VERSION`, `PRODID`. A changed property is rewritten where
/// it stood; of an email, phone or address list, values still present keep
/// their original line, and a removed grouped value takes its group's
/// other lines (an `X-ABLabel`) with it. The UID is never changed. Without
/// a card in `raw`, the result is [`serialize_card`]'s.
pub fn patch(raw: &str, card: &Card) -> String {
    let lines = unfold(raw);
    let begin = lines.iter().position(|l| {
        parse_line(l)
            .is_some_and(|p| p.name == "BEGIN" && p.value.trim().eq_ignore_ascii_case("VCARD"))
    });
    let mut end = None;
    if let Some(begin) = begin {
        let mut depth = 0usize;
        for (i, l) in lines.iter().enumerate().skip(begin + 1) {
            let Some(p) = parse_line(l) else { continue };
            if p.value.trim().eq_ignore_ascii_case("VCARD") {
                match p.name.as_str() {
                    "BEGIN" => depth += 1,
                    "END" if depth == 0 => {
                        end = Some(i);
                        break;
                    }
                    "END" => depth -= 1,
                    _ => {}
                }
            }
        }
    }
    let (Some(begin), Some(end)) = (begin, end) else {
        let mut out = String::new();
        serialize_card(card, &mut out);
        return out;
    };
    let body = &lines[begin + 1..end];
    let old = parse(&lines[begin..=end].join("\r\n"))
        .pop()
        .unwrap_or_default();
    let card = Card {
        uid: old.uid.clone().or_else(|| card.uid.clone()),
        ..card.clone()
    };

    // Each body line: its upper-case name (nested cards count as unmanaged),
    // its group and what it holds.
    let mut depth = 0usize;
    let parsed: Vec<Option<(String, Option<String>, Card)>> = body
        .iter()
        .map(|l| {
            let p = parse_line(l)?;
            let nested = depth > 0;
            if p.value.trim().eq_ignore_ascii_case("VCARD") {
                match p.name.as_str() {
                    "BEGIN" => depth += 1,
                    "END" => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            if nested || depth > 0 || !MANAGED.contains(&p.name.as_str()) {
                return None;
            }
            Some((p.name.clone(), group_of(l), line_card(&p)))
        })
        .collect();

    // What replaces each body line: `None` keeps it.
    let mut replace: Vec<Option<Vec<String>>> = vec![None; body.len()];
    let mut appended: Vec<String> = Vec::new();
    let mut dropped_groups: Vec<String> = Vec::new();
    let mut kept_groups: Vec<String> = Vec::new();
    for name in MANAGED {
        let at: Vec<usize> = (0..body.len())
            .filter(|i| parsed[*i].as_ref().is_some_and(|(n, ..)| n == name))
            .collect();
        let is_list = matches!(name, "EMAIL" | "TEL" | "ADR");
        let unchanged = if is_list {
            list(&old, name) == list(&card, name)
        } else {
            same_single(&old, &card, name)
        };
        if unchanged {
            for i in &at {
                kept_groups.extend(parsed[*i].as_ref().and_then(|(_, g, _)| g.clone()));
            }
            continue;
        }
        let new_lines: Vec<String> = if is_list {
            // Values still present keep their line, in the new order.
            let mut free: Vec<usize> = at.clone();
            let mut new_lines = Vec::new();
            for value in list(&card, name) {
                let found = free.iter().position(|i| {
                    parsed[*i]
                        .as_ref()
                        .is_some_and(|(_, _, c)| list(c, name).first() == Some(value))
                });
                new_lines.push(match found {
                    Some(pos) => {
                        let i = free.remove(pos);
                        kept_groups.extend(parsed[i].as_ref().and_then(|(_, g, _)| g.clone()));
                        body[i].clone()
                    }
                    None => match name {
                        "EMAIL" => email_line(value),
                        "TEL" => tel_line(value),
                        _ => adr_line(value),
                    },
                });
            }
            for i in free {
                let Some((_, group, held)) = &parsed[i] else {
                    continue;
                };
                if list(held, name).is_empty() {
                    // A line without a value (an empty `EMAIL:`) stays.
                    new_lines.push(body[i].clone());
                } else {
                    dropped_groups.extend(group.clone());
                }
            }
            new_lines
        } else {
            // The components a rewrite keeps: N's after family and given
            // name, ORG's units.
            let kept = match name {
                "N" => 2,
                "ORG" => 1,
                _ => usize::MAX,
            };
            let n_rest: Vec<&str> = match at.last() {
                Some(i) if kept != usize::MAX => {
                    let value = parse_line(&body[*i]).map_or("", |p| p.value);
                    split_unescaped(value, ';').into_iter().skip(kept).collect()
                }
                _ => Vec::new(),
            };
            for i in &at {
                dropped_groups.extend(parsed[*i].as_ref().and_then(|(_, g, _)| g.clone()));
            }
            single_lines(&card, name, &n_rest)
        };
        match at.first() {
            Some(first) => {
                replace[*first] = Some(new_lines);
                for i in &at[1..] {
                    replace[*i] = Some(Vec::new());
                }
            }
            None => appended.extend(new_lines),
        }
    }
    dropped_groups.retain(|g| !kept_groups.contains(g));

    let mut out = String::new();
    for l in &lines[begin..=begin] {
        push_folded(&mut out, l);
    }
    for (i, l) in body.iter().enumerate() {
        match &replace[i] {
            Some(new) => new.iter().for_each(|n| push_folded(&mut out, n)),
            None if parsed[i].is_none()
                && group_of(l).is_some_and(|g| dropped_groups.contains(&g)) => {}
            None => push_folded(&mut out, l),
        }
    }
    for l in &appended {
        push_folded(&mut out, l);
    }
    push_folded(&mut out, &lines[end]);
    out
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
            favorite: true,
        }
    }

    /// An Apple-style card with what Tagmail does not model.
    const APPLE: &str = "BEGIN:VCARD\r\n\
        VERSION:3.0\r\n\
        PRODID:-//Apple Inc.//iPhone OS 18.0//EN\r\n\
        N:Lovelace;Ada;Augusta;Countess;\r\n\
        FN:Ada Lovelace\r\n\
        ORG:Analytical Engines;Research\r\n\
        item1.EMAIL;type=INTERNET;type=pref:ada@example.com\r\n\
        item1.X-ABLabel:_$!<Other>!$_\r\n\
        item2.EMAIL;type=INTERNET:old@example.com\r\n\
        item2.X-ABLabel:Club\r\n\
        TEL;type=CELL;type=VOICE;type=pref:+44 20 7946 0000\r\n\
        item3.ADR;type=HOME:;;12 St James's Square;London;;SW1Y 4JH;UK\r\n\
        item3.X-ABADR:gb\r\n\
        PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDA\r\n \
         UUDQwLCwwZEhMPFB0aHx4dGhwcICQuJyAiLCMcHCg3KSwwMTQ0NB8nOT04MjwuMzQy\r\n\
        X-SOCIALPROFILE;type=twitter:https://twitter.com/ada\r\n\
        UID:7E0F1C2B-3A4D-4E5F-8A9B-0C1D2E3F4A5B\r\n\
        END:VCARD\r\n";

    /// The unfolded content lines of `text`.
    fn content_lines(text: &str) -> Vec<String> {
        unfold(text).into_iter().filter(|l| !l.is_empty()).collect()
    }

    #[test]
    fn patch_keeps_photo_labels_and_groups_of_unchanged_values() {
        let card = parse(APPLE).remove(0);
        let edited = Card {
            title: Some("Mathematician".to_owned()),
            favorite: true,
            emails: vec![
                card.emails[0].clone(),
                typed("lovelace@example.org", Some("work")),
            ],
            ..card.clone()
        };
        let text = patch(APPLE, &edited);
        assert_eq!(parse(&text), vec![edited]);
        let lines = content_lines(&text);
        for kept in [
            "PRODID:-//Apple Inc.//iPhone OS 18.0//EN",
            "N:Lovelace;Ada;Augusta;Countess;",
            "item1.EMAIL;type=INTERNET;type=pref:ada@example.com",
            "item1.X-ABLabel:_$!<Other>!$_",
            "TEL;type=CELL;type=VOICE;type=pref:+44 20 7946 0000",
            "item3.ADR;type=HOME:;;12 St James's Square;London;;SW1Y 4JH;UK",
            "item3.X-ABADR:gb",
            "PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDAUUDQwLCwwZEhMPFB0aHx4dGhwcICQuJyAiLCMcHCg3KSwwMTQ0NB8nOT04MjwuMzQy",
            "X-SOCIALPROFILE;type=twitter:https://twitter.com/ada",
            "UID:7E0F1C2B-3A4D-4E5F-8A9B-0C1D2E3F4A5B",
            "ORG:Analytical Engines;Research",
        ] {
            assert!(lines.iter().any(|l| l == kept), "lost {kept:?} in\n{text}");
        }
        // The removed email takes its label with it.
        assert!(!text.contains("old@example.com"), "{text}");
        assert!(!text.contains("item2."), "{text}");
        assert!(lines.contains(&"EMAIL;TYPE=INTERNET;TYPE=work:lovelace@example.org".to_owned()));
        assert!(lines.contains(&"TITLE:Mathematician".to_owned()));
        assert!(lines.contains(&format!("{FAVORITE}:1")));
        assert_eq!(lines.first().map(String::as_str), Some("BEGIN:VCARD"));
        assert_eq!(lines.last().map(String::as_str), Some("END:VCARD"));
        for line in text.split("\r\n") {
            assert!(line.len() <= FOLD_AT, "{line}");
        }
    }

    #[test]
    fn patch_without_changes_keeps_every_line() {
        let card = parse(APPLE).remove(0);
        assert_eq!(content_lines(&patch(APPLE, &card)), content_lines(APPLE));
    }

    #[test]
    fn patch_rewrites_a_changed_name_keeping_its_other_components() {
        let card = parse(APPLE).remove(0);
        let edited = Card {
            family: Some("King".to_owned()),
            formatted_name: Some("Ada King".to_owned()),
            uid: Some("not-the-uid".to_owned()),
            ..card
        };
        let text = patch(APPLE, &edited);
        let lines = content_lines(&text);
        assert!(
            lines.contains(&"N:King;Ada;Augusta;Countess;".to_owned()),
            "{text}"
        );
        assert!(lines.contains(&"FN:Ada King".to_owned()));
        assert!(
            lines.contains(&"UID:7E0F1C2B-3A4D-4E5F-8A9B-0C1D2E3F4A5B".to_owned()),
            "the UID never changes"
        );
        let pos = |p: &str| lines.iter().position(|l| l.starts_with(p)).unwrap();
        assert!(pos("N:") < pos("FN:"), "rewritten where it stood");
    }

    #[test]
    fn patch_removes_a_cleared_favorite_and_values() {
        let text = "BEGIN:VCARD\nVERSION:4.0\nFN:Grace\nX-TAGMAIL-FAVORITE:1\n\
                    NOTE:old\nX-CUSTOM;X-PARAM=a:kept\nEND:VCARD\n";
        let card = parse(text).remove(0);
        assert!(card.favorite);
        let edited = Card {
            favorite: false,
            note: None,
            ..card
        };
        let out = patch(text, &edited);
        assert!(!out.contains(FAVORITE), "{out}");
        assert!(!out.contains("NOTE"), "{out}");
        assert!(out.contains("VERSION:4.0\r\n"));
        assert!(out.contains("X-CUSTOM;X-PARAM=a:kept\r\n"));
        assert_eq!(parse(&out), vec![edited]);
    }

    #[test]
    fn patch_of_text_without_a_card_serializes() {
        let card = full();
        assert_eq!(
            patch("garbage", &card),
            serialize(std::slice::from_ref(&card))
        );
    }

    #[test]
    fn favorite_round_trips_and_reads_true() {
        let text = serialize(&[Card {
            favorite: true,
            ..Card::default()
        }]);
        assert!(text.contains("X-TAGMAIL-FAVORITE:1\r\n"));
        assert!(parse(&text)[0].favorite);
        assert!(parse("BEGIN:VCARD\nX-TAGMAIL-FAVORITE:TRUE\nEND:VCARD\n")[0].favorite);
        assert!(!parse("BEGIN:VCARD\nX-TAGMAIL-FAVORITE:0\nEND:VCARD\n")[0].favorite);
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

    #[test]
    fn patch_keeps_org_units_an_edit_keeps() {
        let raw =
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:A\r\nORG:ACME;Sales\\, West;EMEA\r\nEND:VCARD\r\n";
        let mut card = parse(raw).remove(0);
        assert_eq!(card.org.as_deref(), Some("ACME, Sales, West, EMEA"));
        card.org = Some("ACME Corp, Sales, West, EMEA".into());
        let edited = patch(raw, &card);
        assert!(
            edited.contains("ORG:ACME Corp;Sales\\, West;EMEA\r\n"),
            "{edited}"
        );
        card.org = Some("Other".into());
        let replaced = patch(raw, &card);
        assert!(replaced.contains("ORG:Other\r\n"), "{replaced}");
    }
}
