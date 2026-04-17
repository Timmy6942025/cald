//! Parse iCal/VCALENDAR data into structured Event models

use chrono::{Local, NaiveDate, TimeZone, NaiveDateTime, Utc};
use chrono_tz::Tz;
use crate::models::{Event, ParsedIcalEvent};

/// Parse raw iCal data into a list of ParsedIcalEvent structs
pub fn parse_ical_events(ical_data: &str, calendar_id: &str) -> Vec<Event> {
    let mut events = Vec::new();

    // Simple line-by-line parser for VEVENT blocks
    let unfolded = unfold_lines(ical_data);
    let lines: Vec<&str> = unfolded.lines().collect();

    let mut in_vevent = false;
    let mut current = ParsedIcalEvent::default();

    for line in &lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        if line == "BEGIN:VEVENT" {
            in_vevent = true;
            current = ParsedIcalEvent::default();
            continue;
        }

        if line == "END:VEVENT" {
            in_vevent = false;
            if let Some(evt) = build_event(&current, calendar_id) {
                events.push(evt);
            }
            continue;
        }

        if !in_vevent {
            continue;
        }

        // All iCal properties have the form: PROPERTY;PARAM=VALUE:DATA
        // We split at the first colon to get the property name (with optional params) and the value.
        if let Some(colon_pos) = line.find(':') {
            let prop_part = &line[..colon_pos];
            let value = &line[colon_pos + 1..];

            if prop_part.starts_with("DTSTART") {
                let is_date = prop_part.contains("VALUE=DATE");
                let tzid = extract_tzid(prop_part);
                current.start_time = parse_ical_datetime(value, is_date, tzid.as_deref());
                current.all_day = is_date;
            } else if prop_part.starts_with("DTEND") {
                let is_date = prop_part.contains("VALUE=DATE");
                let tzid = extract_tzid(prop_part);
                current.end_time = parse_ical_datetime(value, is_date, tzid.as_deref());
            } else {
                match prop_part {
                    "UID" => current.uid = value.to_string(),
                    "SUMMARY" => current.summary = unescape_ical(value),
                    "DESCRIPTION" => current.description = Some(unescape_ical(value)),
                    "LOCATION" => current.location = Some(unescape_ical(value)),
                    _ => {}
                }
            }
        }
    }

    events
}

/// Unfold continuation lines in iCal (lines starting with space/tab are continuations)
fn unfold_lines(input: &str) -> String {
    let mut result = String::with_capacity(input.len());

    for line in input.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            // Continuation line — append content (skip the leading space/tab)
            result.push_str(&line[1..]);
        } else if result.is_empty() {
            result.push_str(line);
        } else {
            result.push('\n');
            result.push_str(line);
        }
    }

    result
}

/// Extract TZID from a property like "DTSTART;TZID=America/New_York"
fn extract_tzid(prop_part: &str) -> Option<String> {
    for segment in prop_part.split(';') {
        if let Some(tzid_val) = segment.strip_prefix("TZID=") {
            // RFC 5545 allows quoted TZID values (e.g., TZID="America/New_York")
            return Some(tzid_val.trim_matches('"').to_string());
        }
    }
    None
}

/// Parse an iCal datetime string into a UNIX timestamp.
/// Handles:
/// - DATE format: YYYYMMDD
/// - UTC datetime: YYYYMMDDTHHMMSSZ
/// - Local datetime: YYYYMMDDTHHMMSS (assumed local timezone)
/// - TZID-qualified datetimes are resolved using chrono-tz
fn parse_ical_datetime(value: &str, is_date: bool, tzid: Option<&str>) -> Option<i64> {
    let value = value.trim();

    if is_date || value.len() == 8 {
        // DATE format: YYYYMMDD
        if let Ok(date) = NaiveDate::parse_from_str(value, "%Y%m%d") {
            let dt = date.and_hms_opt(0, 0, 0)?;
            return Some(Local.from_local_datetime(&dt).earliest()?.timestamp());
        }
    }

    // DATETIME format: YYYYMMDDTHHMMSS or YYYYMMDDTHHMMSSZ
    if let Some(stripped) = value.strip_suffix('Z') {
        // UTC time
        if let Ok(dt) = NaiveDateTime::parse_from_str(stripped, "%Y%m%dT%H%M%S") {
            return Some(Utc.from_utc_datetime(&dt).timestamp());
        }
    }

    // Try TZID-qualified time first, then fall back to local
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S") {
        if let Some(tz_name) = tzid {
            // Resolve TZID using chrono-tz
            if let Ok(tz) = tz_name.parse::<Tz>() {
                return Some(tz.from_local_datetime(&dt).earliest()?.timestamp());
            }
            // Unknown TZID — fall through to local
        }
        return Some(Local.from_local_datetime(&dt).earliest()?.timestamp());
    }

    None
}

/// Unescape iCal text encoding
fn unescape_ical(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\\N", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

/// Build an Event from a ParsedIcalEvent, using the raw iCal data
fn build_event(parsed: &ParsedIcalEvent, calendar_id: &str) -> Option<Event> {
    if parsed.uid.is_empty() {
        return None;
    }

    let start_time = parsed.start_time?;
    let end_time = parsed.end_time.unwrap_or_else(|| start_time + 3600); // default 1hr

    Some(Event {
        uid: parsed.uid.clone(),
        calendar_id: calendar_id.to_string(),
        summary: parsed.summary.clone(),
        description: parsed.description.clone(),
        location: parsed.location.clone(),
        start_time,
        end_time,
        all_day: parsed.all_day,
        etag: None,
        ical_data: String::new(), // filled in by the caller
        needs_sync: false,
        notified: false,
    })
}

/// Generate minimal iCal VCALENDAR for a new event
pub fn generate_ical_event(uid: &str, summary: &str, start: i64, end: i64, all_day: bool) -> String {
    use chrono::TimeZone;
    let start_dt = chrono::Utc.timestamp_opt(start, 0).single().unwrap_or_else(chrono::Utc::now);
    let end_dt = chrono::Utc.timestamp_opt(end, 0).single().unwrap_or_else(chrono::Utc::now);

    let (start_fmt, end_fmt) = if all_day {
        (start_dt.format("%Y%m%d").to_string(), end_dt.format("%Y%m%d").to_string())
    } else {
        (
            start_dt.format("%Y%m%dT%H%M%SZ").to_string(),
            end_dt.format("%Y%m%dT%H%M%SZ").to_string(),
        )
    };

    let dtstart_key = if all_day { "DTSTART;VALUE=DATE" } else { "DTSTART" };
    let dtend_key = if all_day { "DTEND;VALUE=DATE" } else { "DTEND" };

    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//cald//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:{uid}\r\n\
         {dtstart_key}:{start_fmt}\r\n\
         {dtend_key}:{end_fmt}\r\n\
         SUMMARY:{summary}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n",
        uid = uid,
        dtstart_key = dtstart_key,
        start_fmt = start_fmt,
        dtend_key = dtend_key,
        end_fmt = end_fmt,
        summary = summary,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unfold_lines() {
        // In iCal, folding inserts CRLF + whitespace. The original content space
        // before the fold is preserved, and the fold-marker whitespace is removed.
        // So "a \r\n long" unfolds to "a long" (original space + remove marker space).
        let input = "DESCRIPTION:This is a \r\n long description \r\n that spans lines";
        let result = unfold_lines(input);
        assert!(result.contains("This is a long description that spans lines"));
    }

    #[test]
    fn test_parse_simple_ical() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     VERSION:2.0\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:test-123\r\n\
                     SUMMARY:Test Meeting\r\n\
                     DTSTART:20240615T090000Z\r\n\
                     DTEND:20240615T100000Z\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].uid, "test-123");
        assert_eq!(events[0].summary, "Test Meeting");
        assert!(!events[0].all_day);
    }

    #[test]
    fn test_parse_all_day_event() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:allday-1\r\n\
                     SUMMARY:Holiday\r\n\
                     DTSTART;VALUE=DATE:20240615\r\n\
                     DTEND;VALUE=DATE:20240616\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 1);
        assert!(events[0].all_day);
    }

    #[test]
    fn test_generate_ical_event() {
        let ical = generate_ical_event("uid-1", "Test Event", 1718438400, 1718442000, false);
        assert!(ical.contains("UID:uid-1"));
        assert!(ical.contains("SUMMARY:Test Event"));
        assert!(ical.contains("BEGIN:VCALENDAR"));
    }
}
