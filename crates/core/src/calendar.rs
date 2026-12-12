//! Bounded ICS subscription subset. Occurrences retain wall-clock time across DST.
use std::collections::{BTreeMap, BTreeSet};
mod recurrence;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub name: String,
    pub email: String,
}
impl Attendee {
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.email
        } else {
            &self.name
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventLink {
    pub uid: String,
    pub title: String,
    #[serde(default)]
    pub attendees: Vec<Attendee>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    pub link: EventLink,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub organizer: Option<Attendee>,
}

/// All-day entries are context, never candidates for an automatic call link.
pub fn overlapping(events: &[CalendarEvent], now: DateTime<Utc>) -> Option<&CalendarEvent> {
    events
        .iter()
        .filter(|event| {
            !event.all_day
                && event.start <= now + Duration::minutes(10)
                && event.end >= now - Duration::minutes(10)
        })
        .min_by_key(|event| {
            (
                (event.start - now).num_seconds().abs(),
                event.start,
                &event.link.uid,
            )
        })
}

pub fn link_meeting(meta: &mut crate::MeetingMeta, event: &CalendarEvent, typed_title: bool) {
    if !typed_title {
        meta.title.clone_from(&event.link.title);
    }
    meta.calendar_event = Some(event.link.clone());
}

/// Returns `true` when an event title matches any non-empty ignore pattern
/// (case-insensitive substring match). Used to hide non-meeting calendar items
/// such as duty shifts or focus blocks from upcoming meetings and auto-linking.
pub fn is_ignored_event(title: &str, patterns: &[String]) -> bool {
    let title = title.to_lowercase();
    patterns.iter().any(|raw| {
        let pattern = raw.trim();
        !pattern.is_empty() && title.contains(&pattern.to_lowercase())
    })
}

/// Normalizes calendar ignore patterns: trims whitespace, drops empty entries,
/// and deduplicates case-insensitively while preserving order.
pub fn normalize_ignored_patterns(patterns: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in patterns {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

#[derive(Debug, thiserror::Error)]
#[error("Некорректный или неподдерживаемый календарь ICS: {0}")]
pub struct CalendarError(&'static str);
type Result<T> = std::result::Result<T, CalendarError>;
type Occurrence = (String, DateTime<Utc>);
type Expansion = (Vec<CalendarEvent>, Option<Occurrence>);

#[derive(Clone)]
struct Property {
    name: String,
    params: BTreeMap<String, String>,
    value: String,
}

// Property delimiters inside quoted parameter values do not separate fields.
fn split_quoted(value: &str, delimiter: char) -> Vec<&str> {
    let mut quoted = false;
    value
        .split(|ch| {
            if ch == '"' {
                quoted = !quoted;
            }
            ch == delimiter && !quoted
        })
        .collect()
}
fn property(line: &str) -> Result<Property> {
    let parts = split_quoted(line, ':');
    let header = parts.first().copied().unwrap_or_default();
    let value = line
        .get(header.len() + 1..)
        .ok_or(CalendarError("строка без значения"))?;
    let mut fields = split_quoted(header, ';').into_iter();
    let name = fields.next().unwrap_or_default().to_ascii_uppercase();
    let mut params = BTreeMap::new();
    for field in fields {
        let (key, value) = field.split_once('=').ok_or(CalendarError("параметр"))?;
        params.insert(
            key.to_ascii_uppercase(),
            unescape_parameter(value.trim_matches('"')),
        );
    }
    Ok(Property {
        name,
        params,
        value: value.into(),
    })
}
fn unescape_parameter(value: &str) -> String {
    let mut chars = value.chars().peekable();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            match chars.peek() {
                Some('n' | 'N') => out.push('\n'),
                Some('\'') => out.push('"'),
                Some('^') => out.push('^'),
                _ => {
                    out.push(ch);
                    continue;
                }
            }
            chars.next();
        } else {
            out.push(ch);
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut chars = text.chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(ch) => out.push(ch),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// IANA TZIDs plus common Outlook Windows IDs. Unknown zones fail explicitly.
pub fn timezone(id: &str) -> Result<Tz> {
    let id = match id {
        // CLDR supplemental/windowsZones.xml, global defaults (territory 001),
        // plus the Samara alias used by some Outlook exporters.
        "AUS Central Standard Time" => "Australia/Darwin",
        "AUS Eastern Standard Time" => "Australia/Sydney",
        "Afghanistan Standard Time" => "Asia/Kabul",
        "Alaskan Standard Time" => "America/Anchorage",
        "Alberta Standard Time" => "America/Edmonton",
        "Aleutian Standard Time" => "America/Adak",
        "Altai Standard Time" => "Asia/Barnaul",
        "Arab Standard Time" => "Asia/Riyadh",
        "Arabian Standard Time" => "Asia/Dubai",
        "Arabic Standard Time" => "Asia/Baghdad",
        "Argentina Standard Time" => "America/Buenos_Aires",
        "Astrakhan Standard Time" => "Europe/Astrakhan",
        "Atlantic Standard Time" => "America/Halifax",
        "Aus Central W. Standard Time" => "Australia/Eucla",
        "Azerbaijan Standard Time" => "Asia/Baku",
        "Azores Standard Time" => "Atlantic/Azores",
        "Bahia Standard Time" => "America/Bahia",
        "Bangladesh Standard Time" => "Asia/Dhaka",
        "Belarus Standard Time" => "Europe/Minsk",
        "Bougainville Standard Time" => "Pacific/Bougainville",
        "British Columbia Standard Time" => "America/Vancouver",
        "Canada Central Standard Time" => "America/Regina",
        "Cape Verde Standard Time" => "Atlantic/Cape_Verde",
        "Caucasus Standard Time" => "Asia/Yerevan",
        "Cen. Australia Standard Time" => "Australia/Adelaide",
        "Central America Standard Time" => "America/Guatemala",
        "Central Asia Standard Time" => "Asia/Bishkek",
        "Central Brazilian Standard Time" => "America/Cuiaba",
        "Central Europe Standard Time" => "Europe/Budapest",
        "Central European Standard Time" => "Europe/Warsaw",
        "Central Pacific Standard Time" => "Pacific/Guadalcanal",
        "Central Standard Time" => "America/Chicago",
        "Central Standard Time (Mexico)" => "America/Mexico_City",
        "Chatham Islands Standard Time" => "Pacific/Chatham",
        "China Standard Time" => "Asia/Shanghai",
        "Cuba Standard Time" => "America/Havana",
        "Dateline Standard Time" => "Etc/GMT+12",
        "E. Africa Standard Time" => "Africa/Nairobi",
        "E. Australia Standard Time" => "Australia/Brisbane",
        "E. Europe Standard Time" => "Europe/Chisinau",
        "E. South America Standard Time" => "America/Sao_Paulo",
        "Easter Island Standard Time" => "Pacific/Easter",
        "Eastern Standard Time" => "America/New_York",
        "Eastern Standard Time (Mexico)" => "America/Cancun",
        "Egypt Standard Time" => "Africa/Cairo",
        "Ekaterinburg Standard Time" => "Asia/Yekaterinburg",
        "FLE Standard Time" => "Europe/Kiev",
        "Fiji Standard Time" => "Pacific/Fiji",
        "GMT Standard Time" => "Europe/London",
        "GTB Standard Time" => "Europe/Bucharest",
        "Georgian Standard Time" => "Asia/Tbilisi",
        "Greenland Standard Time" => "America/Godthab",
        "Greenwich Standard Time" => "Atlantic/Reykjavik",
        "Haiti Standard Time" => "America/Port-au-Prince",
        "Hawaiian Standard Time" => "Pacific/Honolulu",
        "India Standard Time" => "Asia/Calcutta",
        "Iran Standard Time" => "Asia/Tehran",
        "Israel Standard Time" => "Asia/Jerusalem",
        "Jordan Standard Time" => "Asia/Amman",
        "Kaliningrad Standard Time" => "Europe/Kaliningrad",
        "Korea Standard Time" => "Asia/Seoul",
        "Libya Standard Time" => "Africa/Tripoli",
        "Line Islands Standard Time" => "Pacific/Kiritimati",
        "Lord Howe Standard Time" => "Australia/Lord_Howe",
        "Magadan Standard Time" => "Asia/Magadan",
        "Magallanes Standard Time" => "America/Punta_Arenas",
        "Manitoba Standard Time" => "America/Winnipeg",
        "Marquesas Standard Time" => "Pacific/Marquesas",
        "Mauritius Standard Time" => "Indian/Mauritius",
        "Middle East Standard Time" => "Asia/Beirut",
        "Montevideo Standard Time" => "America/Montevideo",
        "Morocco Standard Time" => "Africa/Casablanca",
        "Mountain Standard Time" => "America/Denver",
        "Mountain Standard Time (Mexico)" => "America/Mazatlan",
        "Myanmar Standard Time" => "Asia/Rangoon",
        "N. Central Asia Standard Time" => "Asia/Novosibirsk",
        "Namibia Standard Time" => "Africa/Windhoek",
        "Nepal Standard Time" => "Asia/Katmandu",
        "New Zealand Standard Time" => "Pacific/Auckland",
        "Newfoundland Standard Time" => "America/St_Johns",
        "Norfolk Standard Time" => "Pacific/Norfolk",
        "North Asia East Standard Time" => "Asia/Irkutsk",
        "North Asia Standard Time" => "Asia/Krasnoyarsk",
        "North Korea Standard Time" => "Asia/Pyongyang",
        "Omsk Standard Time" => "Asia/Omsk",
        "Pacific SA Standard Time" => "America/Santiago",
        "Pacific Standard Time" => "America/Los_Angeles",
        "Pacific Standard Time (Mexico)" => "America/Tijuana",
        "Pakistan Standard Time" => "Asia/Karachi",
        "Paraguay Standard Time" => "America/Asuncion",
        "Qyzylorda Standard Time" => "Asia/Qyzylorda",
        "Romance Standard Time" => "Europe/Paris",
        "Russia Time Zone 10" => "Asia/Srednekolymsk",
        "Russia Time Zone 11" => "Asia/Kamchatka",
        "Russia Time Zone 3" => "Europe/Samara",
        "Russian Standard Time" => "Europe/Moscow",
        "SA Eastern Standard Time" => "America/Cayenne",
        "SA Pacific Standard Time" => "America/Bogota",
        "SA Western Standard Time" => "America/La_Paz",
        "SE Asia Standard Time" => "Asia/Bangkok",
        "Saint Pierre Standard Time" => "America/Miquelon",
        "Sakhalin Standard Time" => "Asia/Sakhalin",
        "Samara Standard Time" => "Europe/Samara",
        "Samoa Standard Time" => "Pacific/Apia",
        "Sao Tome Standard Time" => "Africa/Sao_Tome",
        "Saratov Standard Time" => "Europe/Saratov",
        "Singapore Standard Time" => "Asia/Singapore",
        "South Africa Standard Time" => "Africa/Johannesburg",
        "South Sudan Standard Time" => "Africa/Juba",
        "Sri Lanka Standard Time" => "Asia/Colombo",
        "Sudan Standard Time" => "Africa/Khartoum",
        "Syria Standard Time" => "Asia/Damascus",
        "Taipei Standard Time" => "Asia/Taipei",
        "Tasmania Standard Time" => "Australia/Hobart",
        "Tocantins Standard Time" => "America/Araguaina",
        "Tokyo Standard Time" => "Asia/Tokyo",
        "Tomsk Standard Time" => "Asia/Tomsk",
        "Tonga Standard Time" => "Pacific/Tongatapu",
        "Transbaikal Standard Time" => "Asia/Chita",
        "Turkey Standard Time" => "Europe/Istanbul",
        "Turks And Caicos Standard Time" => "America/Grand_Turk",
        "US Eastern Standard Time" => "America/Indianapolis",
        "US Mountain Standard Time" => "America/Phoenix",
        "UTC" => "Etc/UTC",
        "UTC+12" => "Etc/GMT-12",
        "UTC+13" => "Etc/GMT-13",
        "UTC-02" => "Etc/GMT+2",
        "UTC-08" => "Etc/GMT+8",
        "UTC-09" => "Etc/GMT+9",
        "UTC-11" => "Etc/GMT+11",
        "Ulaanbaatar Standard Time" => "Asia/Ulaanbaatar",
        "Venezuela Standard Time" => "America/Caracas",
        "Vladivostok Standard Time" => "Asia/Vladivostok",
        "Volgograd Standard Time" => "Europe/Volgograd",
        "W. Australia Standard Time" => "Australia/Perth",
        "W. Central Africa Standard Time" => "Africa/Lagos",
        "W. Europe Standard Time" => "Europe/Berlin",
        "W. Mongolia Standard Time" => "Asia/Hovd",
        "West Asia Standard Time" => "Asia/Tashkent",
        "West Bank Standard Time" => "Asia/Hebron",
        "West Pacific Standard Time" => "Pacific/Port_Moresby",
        "Yakutsk Standard Time" => "Asia/Yakutsk",
        "Yukon Standard Time" => "America/Whitehorse",
        other => other,
    };
    id.parse().map_err(|_| CalendarError("неизвестный TZID"))
}
#[derive(Clone)]
struct Date {
    wall: NaiveDateTime,
    zone: Tz,
    all_day: bool,
}
impl Date {
    fn utc(&self) -> Result<DateTime<Utc>> {
        wall_utc(self.zone, self.wall)
    }
}
fn wall_utc(zone: Tz, wall: NaiveDateTime) -> Result<DateTime<Utc>> {
    // Fall-back ambiguity uses the first occurrence; nonexistent spring times fail.
    zone.from_local_datetime(&wall)
        .earliest()
        .map(|date| date.with_timezone(&Utc))
        .ok_or(CalendarError("время попало в пропуск DST"))
}
fn date(value: &str, params: &BTreeMap<String, String>, fallback: Tz) -> Result<Date> {
    let all_day = params
        .get("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || value.len() == 8;
    let zone = if value.ends_with('Z') {
        chrono_tz::UTC
    } else {
        params
            .get("TZID")
            .map(|id| timezone(id))
            .transpose()?
            .unwrap_or(fallback)
    };
    let wall = if all_day {
        NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    } else {
        NaiveDateTime::parse_from_str(value.trim_end_matches('Z'), "%Y%m%dT%H%M%S").ok()
    }
    .ok_or(CalendarError("дата"))?;
    Ok(Date {
        wall,
        zone,
        all_day,
    })
}
const EVENT_LIMIT: usize = 10_000;
const FEED_LIMIT: usize = 10_000;
const EVENT_BYTES: usize = 8 * 1024 * 1024;
const FEED_BYTES: usize = 32 * 1024 * 1024;
const FEED_LIMIT_ERROR: &str = "превышен общий лимит 10000 вхождений календаря";
const FEED_BYTES_ERROR: &str = "превышен общий лимит памяти календаря (32 МиБ)";
#[derive(Clone, Copy, Default)]
struct FeedUsage {
    count: usize,
    bytes: usize,
}
fn clean_text(text: &str, cap: usize) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(cap)
        .collect::<String>()
        .trim()
        .to_owned()
}
fn bounded_id(value: &str) -> Result<String> {
    let id = clean_text(value, 1025);
    if id.chars().count() > 1024 {
        return Err(CalendarError("лимит длины UID"));
    }
    Ok(id)
}
fn event_bytes(event: &CalendarEvent) -> usize {
    let attendee_bytes = |a: &Attendee| a.name.len() + a.email.len();
    std::mem::size_of::<CalendarEvent>()
        + event.link.uid.len()
        + event.link.title.len()
        + event.link.call_url.as_ref().map_or(0, String::len)
        + event
            .link
            .attendees
            .iter()
            .map(|a| std::mem::size_of::<Attendee>() + attendee_bytes(a))
            .sum::<usize>()
        + event.organizer.as_ref().map_or(0, attendee_bytes)
}
fn attendee(p: &Property) -> Attendee {
    Attendee {
        name: clean_text(
            &unescape(p.params.get("CN").map(String::as_str).unwrap_or_default()),
            200,
        ),
        email: clean_text(
            &p.value
                .get(..7)
                .filter(|prefix| prefix.eq_ignore_ascii_case("mailto:"))
                .map_or_else(|| p.value.clone(), |_| p.value[7..].to_owned()),
            320,
        ),
    }
}

/// Decide trust before a URL can be displayed as a call link or opened.
pub fn is_allowed_call_link(value: &str) -> bool {
    if value
        .chars()
        .any(|ch| ch == '\\' || ch.is_control() || ch.is_whitespace())
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some_and(|port| port != 443)
    {
        return false;
    }
    // Check the original authority too: URL parsing normalises IDNs and escapes.
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || authority.ends_with(':') {
        return false;
    }
    let raw_host = authority.split(':').next().unwrap_or_default();
    if raw_host.is_empty()
        || !raw_host.is_ascii()
        || !raw_host
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'.')
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    let raw_host = raw_host.to_ascii_lowercase();
    let raw_host = raw_host.strip_suffix('.').unwrap_or(raw_host.as_str());
    if host != raw_host {
        return false;
    }
    if !host.is_ascii()
        || host
            .split('.')
            .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
    {
        return false;
    }
    matches!(
        host,
        "ktalk.ru" | "telemost.yandex.ru" | "meet.google.com" | "zoom.us"
    ) || host.ends_with(".zoom.us")
        || host.ends_with(".ktalk.ru")
}

/// Extract a known HTTPS call link from calendar URL, LOCATION or DESCRIPTION text.
pub fn call_url(text: &str) -> Option<String> {
    text.split(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\''))
        .filter_map(|part| {
            let offset = part.to_ascii_lowercase().find("https://")?;
            let value = part[offset..].trim_end_matches([',', '.', ';', ')', ']', '}']);
            is_allowed_call_link(value).then(|| value.to_owned())
        })
        .next()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkipReason {
    Recurrence,
    Timezone,
    Date,
    Format,
    Limit,
}
impl SkipReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Recurrence => "неподдерживаемое повторение",
            Self::Timezone => "часовой пояс",
            Self::Date => "дата",
            Self::Format => "формат события",
            Self::Limit => "лимит обработки",
        }
    }
}
#[derive(Debug, Clone)]
pub struct SkippedEvent {
    pub title: String,
    pub reason: SkipReason,
}
#[derive(Debug, Clone, Default)]
pub struct ParsedCalendar {
    pub events: Vec<CalendarEvent>,
    pub skipped: Vec<SkippedEvent>,
}
impl CalendarError {
    fn reason(&self) -> SkipReason {
        if self.0.contains("TZID") || self.0.contains("DST") {
            SkipReason::Timezone
        } else if self.0.contains("лимит")
            || self.0.contains("100000")
            || self.0.contains("слишком много")
        {
            SkipReason::Limit
        } else if ["RRULE", "FREQ", "BY", "WKST", "RANGE", "RDATE", "DURATION"]
            .iter()
            .any(|v| self.0.contains(v))
        {
            SkipReason::Recurrence
        } else if self.0.contains("дата") || self.0.contains("DTSTART") || self.0.contains("DTEND")
        {
            SkipReason::Date
        } else {
            SkipReason::Format
        }
    }
}
/// Read-only compatibility entry; the parser always produces event diagnostics.
pub fn parse_ics(
    text: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    fallback: Tz,
) -> Result<Vec<CalendarEvent>> {
    Ok(parse_ics_report(text, from, to, fallback)?.events)
}
/// Expand only the requested window, with a hard work limit for untrusted feeds.
pub fn parse_ics_report(
    text: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    fallback: Tz,
) -> Result<ParsedCalendar> {
    if text.len() > 8 * 1024 * 1024 {
        return Err(CalendarError("файл больше 8 МБ"));
    }
    if to < from || to - from > Duration::days(32) {
        return Err(CalendarError("окно больше 32 дней"));
    }
    let mut lines: Vec<String> = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        if line.starts_with([' ', '\t']) {
            lines
                .last_mut()
                .ok_or(CalendarError("перенос строки"))?
                .push_str(&line[1..]);
        } else {
            lines.push(line.trim_end_matches('\r').into());
        }
    }
    if !lines.iter().any(|line| line == "BEGIN:VCALENDAR")
        || !lines.iter().any(|line| line == "END:VCALENDAR")
    {
        return Err(CalendarError("нет VCALENDAR"));
    }
    let mut result = ParsedCalendar::default();
    let mut event_error = None;
    let mut props = Vec::new();
    let mut components = Vec::new();
    let mut depth = 0usize;
    let mut feed_zone = Ok(fallback);
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line == "BEGIN:VEVENT" {
            if depth > 0 {
                components.push((
                    std::mem::take(&mut props),
                    Some(CalendarError("структура VEVENT")),
                ));
            }
            props.clear();
            event_error = None;
            depth = 1;
        } else if line == "END:VEVENT" {
            if depth != 1 {
                event_error = Some(CalendarError("структура VEVENT"));
            }
            if components.len() >= 10_000 {
                return Err(CalendarError("превышен общий лимит 10000 VEVENT"));
            }
            components.push((std::mem::take(&mut props), event_error.take()));
            depth = 0;
        } else if line == "END:VCALENDAR" && depth > 0 {
            components.push((
                std::mem::take(&mut props),
                Some(CalendarError("незавершённый VEVENT")),
            ));
            depth = 0;
        } else if depth > 0 {
            if line.starts_with("BEGIN:") {
                depth += 1;
            } else if line.starts_with("END:") {
                depth = depth.saturating_sub(1);
            } else if depth == 1 {
                match property(&line) {
                    Ok(p) => props.push(p),
                    Err(error) => event_error = Some(error),
                }
            }
        } else if let Ok(p) = property(&line)
            && p.name == "X-WR-TIMEZONE"
        {
            feed_zone = timezone(&p.value);
        }
    }
    if depth != 0 {
        components.push((props, Some(CalendarError("незавершённый VEVENT"))));
    }
    // Detached instances can precede their master, or move outside this window.
    let mut master_zones = BTreeMap::new();
    for (props, error) in &components {
        if error.is_some() || props.iter().any(|p| p.name == "RECURRENCE-ID") {
            continue;
        }
        if let Some(uid) = props.iter().find(|p| p.name == "UID")
            && let Ok(uid) = bounded_id(&uid.value)
            && let Some(start) = props.iter().find(|p| p.name == "DTSTART")
            && let Ok(start) = date(
                &start.value,
                &start.params,
                *feed_zone.as_ref().unwrap_or(&fallback),
            )
        {
            master_zones.insert(uid, start.zone);
        }
    }
    let mut occurrences: BTreeMap<Occurrence, (bool, CalendarEvent)> = BTreeMap::new();
    let mut usage = FeedUsage::default();
    // Each component is transactional: failed expansion never leaves partial events.
    for detached in [false, true] {
        for (props, error) in &components {
            let recurrence = props.iter().find(|p| p.name == "RECURRENCE-ID");
            if recurrence.is_some() != detached {
                continue;
            }
            let attempt = || -> Result<Expansion> {
                if let Some(error) = error {
                    return Err(CalendarError(error.0));
                }
                let master_zone = recurrence.and_then(|_| {
                    let uid = props.iter().find(|p| p.name == "UID")?;
                    master_zones.get(&bounded_id(&uid.value).ok()?).copied()
                });
                let zone = match &feed_zone {
                    Ok(zone) => *zone,
                    Err(error) => {
                        if props.iter().any(|p| {
                            (p.name == "DTSTART"
                                || (p.name == "RECURRENCE-ID" && master_zone.is_none()))
                                && !p.value.ends_with('Z')
                                && !p.params.contains_key("TZID")
                        }) {
                            return Err(CalendarError(error.0));
                        }
                        fallback
                    }
                };
                let original = if let Some(recurrence) = recurrence {
                    if recurrence.params.contains_key("RANGE") {
                        return Err(CalendarError("RANGE в RECURRENCE-ID"));
                    }
                    let uid = props
                        .iter()
                        .find(|p| p.name == "UID")
                        .ok_or(CalendarError("нет UID"))?;
                    let uid = bounded_id(&uid.value)?;
                    let master_zone = master_zone.unwrap_or(zone);
                    Some((
                        uid,
                        date(&recurrence.value, &recurrence.params, master_zone)?.utc()?,
                    ))
                } else {
                    None
                };
                let mut events = Vec::new();
                let mut available = usage;
                if let Some((_, previous)) = original.as_ref().and_then(|key| occurrences.get(key))
                {
                    available.count -= 1;
                    available.bytes -= event_bytes(previous);
                }
                expand(props, from, to, zone, &mut events, available)?;
                Ok((events, original))
            };
            match attempt() {
                Ok((events, original)) => {
                    if let Some(key) = &original
                        && let Some((_, previous)) = occurrences.remove(key)
                    {
                        usage.count -= 1;
                        usage.bytes -= event_bytes(&previous);
                    }
                    for event in events {
                        let key = original
                            .clone()
                            .unwrap_or_else(|| (event.link.uid.clone(), event.start));
                        occurrences.entry(key).or_insert_with(|| {
                            usage.count += 1;
                            usage.bytes += event_bytes(&event);
                            (detached, event)
                        });
                    }
                }
                Err(error) if [FEED_LIMIT_ERROR, FEED_BYTES_ERROR].contains(&error.0) => {
                    return Err(error);
                }
                Err(error) => result.skipped.push(SkippedEvent {
                    title: props
                        .iter()
                        .find(|p| p.name == "SUMMARY")
                        .map(|p| clean_text(&unescape(&p.value), 500))
                        .filter(|title| !title.is_empty())
                        .unwrap_or_else(|| "Без названия".into()),
                    reason: error.reason(),
                }),
            }
        }
    }
    // Resolve original identities before deduplicating display slots. At a
    // collision, prefer an override to the unmodified master occurrence.
    let mut displayed = BTreeMap::new();
    for (detached, event) in occurrences.into_values() {
        let key = (event.start, event.link.uid.clone());
        if detached {
            displayed.insert(key, event);
        } else {
            displayed.entry(key).or_insert(event);
        }
    }
    result.events = displayed.into_values().collect();
    Ok(result)
}

fn parse_duration(value: &str, all_day: bool) -> Result<(Duration, Duration)> {
    let invalid = || CalendarError("DURATION");
    let mut rest = value
        .strip_prefix('+')
        .unwrap_or(value)
        .strip_prefix('P')
        .ok_or_else(invalid)?;
    let mut take = |unit: char| -> Result<Option<i64>> {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || !rest[digits..].starts_with(unit) {
            return Ok(None);
        }
        let n = rest[..digits].parse().map_err(|_| invalid())?;
        rest = &rest[digits + 1..];
        Ok(Some(n))
    };
    let weeks = take('W')?;
    let days = take('D')?;
    let nominal = weeks
        .unwrap_or(0)
        .checked_mul(7)
        .and_then(|n| n.checked_add(days.unwrap_or(0)))
        .and_then(Duration::try_days)
        .ok_or_else(invalid)?;
    if rest.is_empty() && (weeks.is_some() || days.is_some()) {
        return Ok((nominal, Duration::zero()));
    }
    if all_day {
        return Err(invalid());
    }
    rest = rest.strip_prefix('T').ok_or_else(invalid)?;
    let mut clock = Duration::zero();
    let mut any = false;
    for (unit, scale) in [('H', 3600), ('M', 60), ('S', 1)] {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || !rest[digits..].starts_with(unit) {
            continue;
        }
        let n = rest[..digits].parse::<i64>().map_err(|_| invalid())?;
        clock = n
            .checked_mul(scale)
            .and_then(Duration::try_seconds)
            .and_then(|value| clock.checked_add(&value))
            .ok_or_else(invalid)?;
        rest = &rest[digits + 1..];
        any = true;
    }
    if !any || !rest.is_empty() {
        return Err(invalid());
    }
    Ok((nominal, clock))
}

fn expand(
    props: &[Property],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    fallback: Tz,
    out: &mut Vec<CalendarEvent>,
    usage: FeedUsage,
) -> Result<()> {
    let mut budget = 100_000usize;
    let get = |name: &str| props.iter().find(|p| p.name == name);
    if get("STATUS").is_some_and(|p| p.value.eq_ignore_ascii_case("CANCELLED")) {
        return Ok(());
    }
    let start = get("DTSTART").ok_or(CalendarError("нет DTSTART"))?;
    let start = date(&start.value, &start.params, fallback)?;
    let end = get("DTEND")
        .map(|p| date(&p.value, &p.params, start.zone))
        .transpose()?;
    let (days, clock) = match (&end, get("DURATION")) {
        (Some(_), Some(_)) => return Err(CalendarError("DTEND вместе с DURATION")),
        (Some(end), None) if start.all_day => (end.wall - start.wall, Duration::zero()),
        (Some(end), None) => (Duration::zero(), end.utc()? - start.utc()?),
        (None, Some(value)) => parse_duration(&value.value, start.all_day)?,
        (None, None) if start.all_day => (Duration::days(1), Duration::zero()),
        (None, None) => (Duration::zero(), Duration::hours(1)),
    };
    let duration = days.checked_add(&clock).ok_or(CalendarError("DURATION"))?;
    if duration < Duration::zero() {
        return Err(CalendarError("DTEND раньше DTSTART"));
    }
    let title = get("SUMMARY")
        .map(|p| clean_text(&unescape(&p.value), 500))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Встреча".into());
    let uid = bounded_id(&get("UID").ok_or(CalendarError("нет UID"))?.value)?;
    let attendees: Vec<_> = props
        .iter()
        .filter(|p| p.name == "ATTENDEE")
        .take(257)
        .map(attendee)
        .collect();
    if attendees.len() > 256 {
        return Err(CalendarError("лимит участников события"));
    }
    let organizer = get("ORGANIZER").map(attendee);
    let url = ["URL", "LOCATION", "DESCRIPTION"]
        .into_iter()
        .filter_map(get)
        .find_map(|p| call_url(&unescape(&p.value).chars().take(16_384).collect::<String>()));
    if url.as_ref().is_some_and(|url| url.len() > 2048) {
        return Err(CalendarError("лимит длины ссылки звонка"));
    }
    let link = EventLink {
        uid,
        title,
        attendees,
        call_url: url,
    };
    let mut excluded = BTreeSet::new();
    for p in props.iter().filter(|p| p.name == "EXDATE") {
        for value in p.value.split(',') {
            excluded.insert(date(value, &p.params, start.zone)?.utc()?);
        }
    }
    let template = CalendarEvent {
        link,
        start: start.utc()?,
        end: start.utc()?, // Set for each occurrence below.
        all_day: start.all_day,
        organizer,
    };
    let entry_bytes = event_bytes(&template);
    let mut seen = BTreeSet::new();
    let mut add = |begin: DateTime<Utc>, wall: NaiveDateTime| -> Result<()> {
        // Nominal weeks/days follow wall time across DST. Hours are elapsed time.
        let after_days = if days.is_zero() {
            begin
        } else {
            wall_utc(
                start.zone,
                wall.checked_add_signed(days)
                    .ok_or(CalendarError("DURATION"))?,
            )?
        };
        let finish = after_days
            .checked_add_signed(clock)
            .ok_or(CalendarError("DURATION"))?;
        if begin <= to && finish >= from && !excluded.contains(&begin) {
            if !seen.insert(begin) {
                return Ok(());
            }
            let bytes = entry_bytes
                .checked_mul(out.len() + 1)
                .ok_or(CalendarError("лимит памяти события"))?;
            if out.len() >= EVENT_LIMIT || bytes > EVENT_BYTES {
                return Err(CalendarError("превышен лимит вхождений или памяти события"));
            }
            if usage.count + out.len() >= FEED_LIMIT {
                return Err(CalendarError(FEED_LIMIT_ERROR));
            }
            if usage.bytes + bytes > FEED_BYTES {
                return Err(CalendarError(FEED_BYTES_ERROR));
            }
            let mut event = template.clone();
            event.start = begin;
            event.end = finish;
            out.push(event);
        }
        Ok(())
    };
    for p in props.iter().filter(|p| p.name == "RDATE") {
        if p.params
            .get("VALUE")
            .is_some_and(|v| v.eq_ignore_ascii_case("PERIOD"))
        {
            return Err(CalendarError("RDATE PERIOD не поддержан"));
        }
        for value in p.value.split(',') {
            budget = budget
                .checked_sub(1)
                .ok_or(CalendarError("превышен лимит RDATE"))?;
            let extra = date(value, &p.params, start.zone)?.utc()?;
            add(extra, extra.with_timezone(&start.zone).naive_local())?;
        }
    }
    // Resolve recurring wall times once; explicit UTC RDATEs remain absolute.
    let mut emit = |wall| match wall_utc(start.zone, wall) {
        Ok(begin) => add(begin, wall),
        Err(_) => Ok(()),
    };
    if let Some(rule) = get("RRULE") {
        recurrence::expand(
            &rule.value,
            &start,
            from.checked_sub_signed(duration)
                .and_then(|date| {
                    date.checked_sub_signed(if days.is_zero() {
                        Duration::zero()
                    } else {
                        Duration::days(1)
                    })
                })
                .ok_or(CalendarError("DURATION"))?,
            to,
            &mut budget,
            emit,
        )
    } else {
        emit(start.wall)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn utc(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }
    const YANDEX: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test Yandex-style fixture//RU\r\nX-WR-TIMEZONE:Europe/Moscow\r\nBEGIN:VEVENT\r\nUID:team-1\r\nDTSTART;TZID=Europe/Moscow:20261026T120000\r\nDTEND;TZID=Europe/Moscow:20261026T130000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE;COUNT=5\r\nEXDATE;TZID=Europe/Moscow:20261028T120000\r\nSUMMARY:Планирование\\, команда\r\nATTENDEE;CN=\"Иван Петров\":mailto:ivan@example.org\r\nORGANIZER;CN=Ольга:mailto:olga@example.org\r\nDESCRIPTION:Звонок https://telemost.yandex.ru/j/\r\n 123\\nПовестка\r\nBEGIN:VALARM\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:day\r\nDTSTART;VALUE=DATE:20261027\r\nDTEND;VALUE=DATE:20261028\r\nSUMMARY:Отпуск\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    #[test]
    fn yandex_moscow_all_day_weekly_exdate_and_linking() {
        let events = parse_ics(
            YANDEX,
            utc("2026-10-26T00:00:00Z"),
            utc("2026-11-12T00:00:00Z"),
            chrono_tz::UTC,
        )
        .unwrap();
        assert_eq!(events.len(), 5);
        let event = &events[0];
        assert_eq!(event.start, utc("2026-10-26T09:00:00Z"));
        assert_eq!(event.link.title, "Планирование, команда");
        assert_eq!(event.link.attendees[0].label(), "Иван Петров");
        assert_eq!(event.link.attendees[0].email, "ivan@example.org");
        assert_eq!(event.organizer.as_ref().unwrap().name, "Ольга");
        assert_eq!(
            event.link.call_url.as_deref(),
            Some("https://telemost.yandex.ru/j/123")
        );
        assert!(events[1].all_day);
        assert_eq!(events[1].end - events[1].start, Duration::days(1));
        assert!(
            !events
                .iter()
                .any(|e| e.start == utc("2026-10-28T09:00:00Z"))
        );
        assert!(overlapping(&events, utc("2026-10-26T08:50:00Z")).is_some());
        assert!(overlapping(&events, utc("2026-10-26T08:49:59Z")).is_none());
        assert!(overlapping(&events, utc("2026-10-27T10:00:00Z")).is_none());
        let mut meta = crate::MeetingMeta::new("typed", event.start);
        link_meeting(&mut meta, event, true);
        assert_eq!(meta.title, "typed");
        link_meeting(&mut meta, event, false);
        assert_eq!(meta.title, event.link.title);
        assert_eq!(meta.calendar_event.as_ref().unwrap().uid, "team-1");
        let yaml = serde_yaml::to_string(&meta).unwrap();
        assert_eq!(
            serde_yaml::from_str::<crate::MeetingMeta>(&yaml).unwrap(),
            meta
        );
        meta.calendar_event = None;
        assert!(
            serde_yaml::from_str::<crate::MeetingMeta>(&serde_yaml::to_string(&meta).unwrap())
                .unwrap()
                .calendar_event
                .is_none()
        );
    }
    #[test]
    fn call_link_allowlist_parses_urls_before_trusting_hosts() {
        for (value, allowed) in [
            (r"https://evil.example\.zoom.us/j/1", false),
            ("http://zoom.us/j/1", false),
            ("https://zoom.us@evil.example/", false),
            ("https://evil.example/?x=zoom.us", false),
            ("https://notzoom.us/", false),
            ("https://zoom.us.evil.example/", false),
            ("https://ZOOM.US./j/1", true),
            ("https://us02web.zoom.us/j/1", true),
            ("https://sub.meet.google.com/", false),
            ("https://ｚｏｏｍ.us/", false),
            ("https://xn--zm-6kcb.us/", false),
            ("https://zoom.us:8443/j/1", false),
            ("https://zoom.us:443/j/1", true),
            ("https://@zoom.us/", false),
            ("https://zoom.us:/", false),
            ("https:////zoom.us/j/1", false),
            ("https://%7aoom.us/", false),
            ("https://zoom.us/j/1\n", false),
            ("https://zoom.us/j/ 1", false),
            ("https://zoom.us/j/1\u{7f}", false),
            ("https://telemost.yandex.ru/j/1", true),
            ("https://space.ktalk.ru/room123", true),
            ("https://one.space.ktalk.ru/room123", true),
            ("https://ktalk.ru.evil.example/", false),
            ("https://evil-ktalk.ru/", false),
            ("https://space.ktalk.ru@evil.example/", false),
            ("http://space.ktalk.ru/x", false),
            ("https://ktalk.ru/j/1", true),
            ("https://meet.google.com/example", true),
        ] {
            assert_eq!(is_allowed_call_link(value), allowed, "{value:?}");
        }
        assert_eq!(
            call_url("Встречаемся (https://zoom.us/j/1)."),
            Some("https://zoom.us/j/1".into())
        );
        let description = r"https://evil.example\\.zoom.us/j/1";
        assert!(call_url(&unescape(description)).is_none());
        let text = format!(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:unsafe\nDTSTART:20261115T100000Z\nDTEND:20261115T110000Z\nDESCRIPTION:{description}\nEND:VEVENT\nEND:VCALENDAR"
        );
        let events = parse_ics(
            &text,
            utc("2026-11-15T00:00:00Z"),
            utc("2026-11-16T00:00:00Z"),
            chrono_tz::UTC,
        )
        .unwrap();
        assert!(events[0].link.call_url.is_none());
    }
    #[test]
    fn floating_overrides_keep_original_identity_across_moves() {
        let text = "BEGIN:VCALENDAR\nx-wr-timezone;VALUE=TEXT:Europe/London\nBEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261101T120000\nDTSTART:20261102T090000Z\nSUMMARY:Moved\nDURATION:PT30M\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nDTSTART;TZID=Russian Standard Time:20261101T120000\nRRULE:FREQ=DAILY;COUNT=2\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261102T120000\nSTATUS:cancelled\nEND:VEVENT\nEND:VCALENDAR";
        let events = parse_ics(
            text,
            utc("2026-11-01T00:00:00Z"),
            utc("2026-11-03T00:00:00Z"),
            chrono_tz::UTC,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].link.title, "Moved");
        assert_eq!(events[0].end, utc("2026-11-02T09:30:00Z"));
        let collision = text.replace(
            "BEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261102T120000\nSTATUS:cancelled\nEND:VEVENT\n",
            "",
        );
        assert_ne!(collision, text);
        let events = parse_ics(
            &collision,
            utc("2026-11-01T00:00:00Z"),
            utc("2026-11-03T00:00:00Z"),
            chrono_tz::UTC,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].link.title, "Moved");
    }

    #[test]
    fn durations_parameter_escapes_and_windows_timezones() {
        assert_eq!(unescape_parameter("^^n^n^'^^^x"), "^n\n\"^^x");
        assert_eq!(
            parse_duration("P1W2DT3H4M5S", false).unwrap(),
            (Duration::days(9), Duration::seconds(11045))
        );
        for bad in [
            "P",
            "PT",
            "P1DT",
            "-P1D",
            "PT1M3H",
            "P9999999999999999W",
            "P1S",
        ] {
            assert!(parse_duration(bad, false).is_err(), "{bad}");
        }
        for zone in [
            "Samara",
            "Ekaterinburg",
            "Belarus",
            "N. Central Asia",
            "FLE",
            "Turkey",
            "India",
            "China",
            "Tokyo",
            "Singapore",
            "Arabian",
        ] {
            assert!(timezone(&format!("{zone} Standard Time")).is_ok(), "{zone}");
        }
        let text = "BEGIN:VCALENDAR\nx-wr-timezone;VALUE=TEXT:Ekaterinburg Standard Time\nBEGIN:VEVENT\nUID:zero\nDTSTART:20261101T120000\nDTEND:20261101T120000\nEND:VEVENT\nBEGIN:VEVENT\nUID:dst\nDTSTART;TZID=America/New_York:20261031T090000\nDURATION:P1D\nEND:VEVENT\nEND:VCALENDAR";
        let events = parse_ics(
            text,
            utc("2026-10-31T00:00:00Z"),
            utc("2026-11-03T00:00:00Z"),
            chrono_tz::UTC,
        )
        .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].end - events[0].start, Duration::hours(25));
        assert_eq!(events[1].start, utc("2026-11-01T07:00:00Z"));
        assert_eq!(events[1].end, events[1].start);
    }

    #[test]
    fn daily_until_dst_and_windows_zone() {
        let text = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:dst\nDTSTART;TZID=Eastern Standard Time:20261031T100000\nDTEND;TZID=Eastern Standard Time:20261031T110000\nRRULE:FREQ=DAILY;UNTIL=20261102T150000Z\nEND:VEVENT\nEND:VCALENDAR";
        let events = parse_ics(
            text,
            utc("2026-10-30T00:00:00Z"),
            utc("2026-11-10T00:00:00Z"),
            chrono_tz::UTC,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].start, utc("2026-10-31T14:00:00Z"));
        assert_eq!(events[1].start, utc("2026-11-01T15:00:00Z"));
        assert_eq!(events[2].start, utc("2026-11-02T15:00:00Z"));
        assert_eq!(call_url("https://zoom.us.evil.org/j/1"), None);
        assert_eq!(call_url("https://zoom.us@evil.org/j/1"), None);
        assert_eq!(
            call_url("https://us02web.zoom.us/j/1"),
            Some("https://us02web.zoom.us/j/1".into())
        );
    }

    #[test]
    fn ignored_event_matching_is_case_insensitive_and_normalized() {
        let patterns = normalize_ignored_patterns([
            "  Duty: ".into(),
            "".into(),
            "   ".into(),
            "duty:".into(),
            "Обед".into(),
        ]);
        assert_eq!(patterns, vec!["Duty:", "Обед"]);
        assert!(is_ignored_event("Duty: Ivan Khramov", &patterns));
        assert!(is_ignored_event("duty: weekend", &patterns));
        assert!(is_ignored_event("Большой ОБЕД с командой", &patterns));
        assert!(!is_ignored_event("Juliett pre meet", &patterns));
        assert!(!is_ignored_event("Any meeting", &["".into(), "   ".into()]));
    }
}

#[cfg(test)]
mod recurrence_tests {
    use super::*;
    #[test]
    fn modified_and_cancelled_occurrences_replace_the_original() {
        let text = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:x\nDTSTART:20261026T100000Z\nDTEND:20261026T110000Z\nRRULE:FREQ=WEEKLY;COUNT=3;BYDAY=MO\nSUMMARY:Regular\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261102T100000Z\nDTSTART:20261102T120000Z\nDTEND:20261102T130000Z\nSUMMARY:Moved\nEND:VEVENT\nBEGIN:VEVENT\nUID:x\nRECURRENCE-ID:20261109T100000Z\nSTATUS:CANCELLED\nEND:VEVENT\nEND:VCALENDAR";
        let start = DateTime::parse_from_rfc3339("2026-10-25T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let events = parse_ics(text, start, start + Duration::days(20), chrono_tz::UTC).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].link.title, "Moved");
        assert_eq!(events[1].start.format("%H:%M").to_string(), "12:00");
        assert!(
            parse_ics(
                &text.replace("FREQ=WEEKLY", "FREQ=HOURLY"),
                start,
                start + Duration::days(20),
                chrono_tz::UTC
            )
            .is_ok()
        );
        assert!(parse_ics("", start, start, chrono_tz::UTC).is_err());
        assert!(timezone("Unknown Standard Time").is_err());
    }
}

#[cfg(test)]
mod recurrence_tests_extended;
