//! Parse iCal/VCALENDAR data into structured Event models
//!
//! Supports:
//! - TZID-qualified datetimes (e.g., DTSTART;TZID=America/New_York:20240615T090000)
//! - VTIMEZONE blocks (parsed for TZID mapping)
//! - Basic RRULE expansion (generates recurring event instances)
//! - Proper iCal line unfolding

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use tracing::{debug, warn};

use crate::models::{Event, ParsedIcalEvent};

/// Expand RRULE occurrences up to this far in the future (2 years)
const RRULE_HORIZON_DAYS: i64 = 730;

/// Parse raw iCal data into a list of Event structs.
/// For events with RRULE, generates recurring instances with UIDs of the form
/// `{original_uid}_{start_timestamp}`.
#[allow(dead_code)]
pub fn parse_ical_events(ical_data: &str, calendar_id: &str) -> Vec<Event> {
    parse_ical_events_with_limit(ical_data, calendar_id, 100)
}

/// Parse raw iCal data with a configurable RRULE expansion limit.
pub fn parse_ical_events_with_limit(
    ical_data: &str,
    calendar_id: &str,
    rrule_limit: usize,
) -> Vec<Event> {
    let mut events = Vec::new();

    let unfolded = unfold_lines(ical_data);
    let lines: Vec<&str> = unfolded.lines().collect();

    // First pass: collect VTIMEZONE definitions
    let tz_map = parse_vtimezones(&lines);

    // Second pass: parse VEVENT blocks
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
            let expanded = build_and_expand_events(&current, calendar_id, &tz_map, rrule_limit);
            events.extend(expanded);
            continue;
        }

        if !in_vevent {
            continue;
        }

        // Parse property — handle TZID parameter
        if let Some(colon_pos) = find_property_colon(line) {
            let prop_part = &line[..colon_pos];
            let value = &line[colon_pos + 1..];

            if prop_part.starts_with("DTSTART") {
                let is_date = prop_part.contains("VALUE=DATE");
                let tzid = extract_tzid(prop_part);
                current.tzid = tzid;
                current.start_time =
                    parse_ical_datetime(value, is_date, current.tzid.as_deref(), &tz_map);
                current.all_day = is_date;
            } else if prop_part.starts_with("DTEND") {
                let is_date = prop_part.contains("VALUE=DATE");
                let tzid = extract_tzid(prop_part);
                // Use DTSTART's tzid if DTEND doesn't specify one
                let effective_tzid = tzid.as_deref().or(current.tzid.as_deref());
                current.end_time = parse_ical_datetime(value, is_date, effective_tzid, &tz_map);
            } else if prop_part.starts_with("RRULE") {
                current.rrule = Some(value.to_string());
            } else if prop_part == "UID" {
                current.uid = value.to_string();
            } else if prop_part == "SUMMARY" {
                current.summary = unescape_ical(value);
            } else if prop_part == "DESCRIPTION" {
                current.description = Some(unescape_ical(value));
            } else if prop_part == "LOCATION" {
                current.location = Some(unescape_ical(value));
            }
            // Ignore EXDATE, RDATE, RECURRENCE-ID for now (basic RRULE support)
        }
    }

    events
}

/// Find the colon that separates property name from value.
/// Skips colons inside quoted parameter values (e.g., TZID="America/New_York:xxx").
fn find_property_colon(line: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => return Some(i),
            _ => {}
        }
    }
    None
}

/// Extract TZID from a property parameter string like "DTSTART;TZID=America/New_York"
/// or "DTSTART;TZID="America/New_York"" (quoted).
fn extract_tzid(prop_part: &str) -> Option<String> {
    for segment in prop_part.split(';') {
        if let Some(rest) = segment.strip_prefix("TZID=") {
            // Remove surrounding quotes if present
            let tzid = rest.trim_matches('"');
            return Some(tzid.to_string());
        }
    }
    None
}

/// Parse VTIMEZONE blocks to build a TZID -> chrono-tz mapping.
/// This is a best-effort parse — we try to match common TZID names.
fn parse_vtimezones(lines: &[&str]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut in_vtimezone = false;
    let mut current_tzid = String::new();

    for line in lines {
        let line = line.trim();
        if line == "BEGIN:VTIMEZONE" {
            in_vtimezone = true;
            current_tzid.clear();
        } else if line == "END:VTIMEZONE" {
            in_vtimezone = false;
            // Try to resolve the TZID to a chrono-tz identifier
            if !current_tzid.is_empty() && resolve_tzid(&current_tzid).is_some() {
                map.insert(current_tzid.clone(), current_tzid.clone());
            }
        } else if in_vtimezone {
            if let Some(colon_pos) = line.find(':') {
                let prop = &line[..colon_pos];
                let value = &line[colon_pos + 1..];
                if prop == "TZID" {
                    current_tzid = value.trim_matches('"').to_string();
                }
            }
        }
    }

    map
}

/// Resolve a TZID string to a chrono_tz::Tz timezone.
/// Handles common patterns like "America/New_York", "/mozilla.org/blah/America/New_York", etc.
fn resolve_tzid(tzid: &str) -> Option<Tz> {
    // Try the TZID directly
    if let Ok(tz) = tzid.parse::<Tz>() {
        return Some(tz);
    }

    // Try stripping non-standard prefixes like "/mozilla.org/...", "/citadel.org/..."
    // by trying every suffix after each '/' (e.g., "/mozilla.org/America/New_York"
    // -> try "America/New_York", then "New_York")
    let mut remaining = tzid;
    while let Some(slash_pos) = remaining.find('/') {
        remaining = &remaining[slash_pos + 1..];
        if let Ok(tz) = remaining.parse::<Tz>() {
            return Some(tz);
        }
    }

    // Try common abbreviation mappings
    let mappings = [
        ("EST", "America/New_York"),
        ("EDT", "America/New_York"),
        ("CST", "America/Chicago"),
        ("CDT", "America/Chicago"),
        ("MST", "America/Denver"),
        ("MDT", "America/Denver"),
        ("PST", "America/Los_Angeles"),
        ("PDT", "America/Los_Angeles"),
        ("GMT", "Etc/GMT"),
        ("UTC", "Etc/UTC"),
    ];

    for (alias, full) in mappings {
        if tzid == alias {
            if let Ok(tz) = full.parse::<Tz>() {
                return Some(tz);
            }
        }
    }

    None
}

/// Parse an iCal datetime string into a UNIX timestamp (UTC).
/// Handles:
/// - DATE format: YYYYMMDD
/// - UTC datetime: YYYYMMDDTHHMMSSZ
/// - Local datetime: YYYYMMDDTHHMMSS (assumed local timezone)
/// - TZID-qualified datetime: resolved using chrono-tz
fn parse_ical_datetime(
    value: &str,
    is_date: bool,
    tzid: Option<&str>,
    _tz_map: &std::collections::HashMap<String, String>,
) -> Option<i64> {
    let value = value.trim();

    if is_date || value.len() == 8 {
        // DATE format: YYYYMMDD
        if let Ok(date) = NaiveDate::parse_from_str(value, "%Y%m%d") {
            let dt = date.and_hms_opt(0, 0, 0)?;
            // All-day events: use local timezone
            return Some(Local.from_local_datetime(&dt).earliest()?.timestamp());
        }
    }

    // UTC datetime: YYYYMMDDTHHMMSSZ
    if let Some(stripped) = value.strip_suffix('Z') {
        if let Ok(dt) = NaiveDateTime::parse_from_str(stripped, "%Y%m%dT%H%M%S") {
            return Some(Utc.from_utc_datetime(&dt).timestamp());
        }
    }

    // Local or TZID-qualified datetime
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S") {
        if let Some(tz_name) = tzid {
            // Try to resolve TZID to a chrono-tz timezone
            if let Some(tz) = resolve_tzid(tz_name) {
                let local_dt = tz.from_local_datetime(&dt).earliest()?;
                return Some(local_dt.timestamp());
            }
            // Fallback: warn and use system local timezone
            warn!(
                "Unrecognized TZID '{}', falling back to local timezone",
                tz_name
            );
        }
        return Some(Local.from_local_datetime(&dt).earliest()?.timestamp());
    }

    None
}

/// Build Event(s) from a ParsedIcalEvent, expanding RRULE if present.
fn build_and_expand_events(
    parsed: &ParsedIcalEvent,
    calendar_id: &str,
    _tz_map: &std::collections::HashMap<String, String>,
    rrule_limit: usize,
) -> Vec<Event> {
    if parsed.uid.is_empty() {
        return Vec::new();
    }

    let start_time = match parsed.start_time {
        Some(t) => t,
        None => return Vec::new(),
    };
    let end_time = parsed.end_time.unwrap_or_else(|| start_time + 3600);
    let duration = end_time - start_time;

    // Validate start < end for non-all-day events
    if !parsed.all_day && start_time > end_time {
        warn!(
            "Event '{}' has start_time > end_time, skipping",
            parsed.summary
        );
        return Vec::new();
    }

    // Build the base event
    let base_event = Event {
        uid: parsed.uid.clone(),
        base_uid: parsed.uid.clone(),
        calendar_id: calendar_id.to_string(),
        summary: parsed.summary.clone(),
        description: parsed.description.clone(),
        location: parsed.location.clone(),
        start_time,
        end_time,
        all_day: parsed.all_day,
        etag: None,
        ical_data: String::new(),
        rrule: parsed.rrule.clone(),
        tzid: parsed.tzid.clone(),
        needs_sync: false,
        notified: false,
    };

    // If no RRULE, return just the base event
    let rrule_str = match &parsed.rrule {
        Some(r) if !r.is_empty() => r,
        _ => return vec![base_event],
    };

    // Expand RRULE occurrences
    let mut events = Vec::new();

    // Parse DTSTART as a chrono DateTime for RRULE expansion
    let dtstart = match Utc.timestamp_opt(start_time, 0).single() {
        Some(dt) => dt,
        None => {
            debug!("Could not parse DTSTART for RRULE expansion, returning base event only");
            return vec![base_event];
        }
    };

    // Compute the horizon end time
    let horizon_ts = Utc::now().timestamp() + (RRULE_HORIZON_DAYS * 86400);

    // Simple RRULE expansion: parse FREQ and BYDAY manually
    // This handles the most common patterns without needing the rrule crate
    let freq = parse_rrule_freq(rrule_str);
    let byday = parse_rrule_byday(rrule_str);
    let interval = parse_rrule_interval(rrule_str).unwrap_or(1);
    let count = parse_rrule_count(rrule_str);

    // Helper: generate UID for an occurrence.
    // The first occurrence (i == 0) keeps the original UID (the CalDAV master event).
    // Subsequent occurrences get a "{uid}_{timestamp}" suffix.
    let make_uid = |i: u32, base_uid: &str, ts: i64| -> String {
        if i == 0 {
            base_uid.to_string()
        } else {
            format!("{}_{}", base_uid, ts)
        }
    };

    match freq {
        Some(RruleFreq::Daily) => {
            let mut days_offset = 0i64;
            let mut occurrence_ts = start_time;
            let mut i = 0u32;
            while occurrence_ts <= horizon_ts {
                if let Some(c) = count {
                    if i >= c {
                        break;
                    }
                }
                if i >= rrule_limit as u32 {
                    break;
                }

                events.push(Event {
                    uid: make_uid(i, &parsed.uid, occurrence_ts),
                    base_uid: parsed.uid.clone(),
                    start_time: occurrence_ts,
                    end_time: occurrence_ts + duration,
                    ..base_event.clone()
                });

                i += 1;
                days_offset += interval;
                occurrence_ts = advance_days(start_time, parsed.tzid.as_deref(), days_offset);
            }
        }
        Some(RruleFreq::Weekly) => {
            if byday.is_empty() {
                // No BYDAY: same day of week, every interval weeks
                let mut weeks_offset = 0i64;
                let mut occurrence_ts = start_time;
                let mut i = 0u32;
                while occurrence_ts <= horizon_ts {
                    if let Some(c) = count {
                        if i >= c {
                            break;
                        }
                    }
                    if i >= rrule_limit as u32 {
                        break;
                    }

                    events.push(Event {
                        uid: make_uid(i, &parsed.uid, occurrence_ts),
                        base_uid: parsed.uid.clone(),
                        start_time: occurrence_ts,
                        end_time: occurrence_ts + duration,
                        ..base_event.clone()
                    });

                    i += 1;
                    weeks_offset += interval;
                    occurrence_ts =
                        advance_days(start_time, parsed.tzid.as_deref(), weeks_offset * 7);
                }
            } else {
                // With BYDAY: expand to specific days each week
                // Use the local weekday of the start_time when TZID is available
                let start_weekday = parsed
                    .tzid
                    .as_deref()
                    .and_then(resolve_tzid)
                    .and_then(|tz| tz.timestamp_opt(start_time, 0).earliest())
                    .map(|dt| dt.weekday().num_days_from_monday() as i64)
                    .unwrap_or_else(|| dtstart.weekday().num_days_from_monday() as i64);

                let mut target_days: Vec<i64> = byday
                    .iter()
                    .filter_map(|d| day_to_weekday_offset(d))
                    .collect();

                // If no valid target days after filtering, fall back to start weekday
                if target_days.is_empty() {
                    target_days = vec![start_weekday];
                }

                let mut week_count = 0i64;
                let mut i = 0u32;
                let mut occurrence_horizon = start_time;

                while occurrence_horizon <= horizon_ts {
                    if let Some(c) = count {
                        if i >= c {
                            break;
                        }
                    }
                    if i >= rrule_limit as u32 {
                        break;
                    }

                    if interval > 1 && week_count > 0 && week_count % interval != 0 {
                        week_count += 1;
                        occurrence_horizon =
                            advance_days(start_time, parsed.tzid.as_deref(), week_count * 7);
                        continue;
                    }

                    for &day_offset in &target_days {
                        let total_days_offset = (week_count * 7) + (day_offset - start_weekday);
                        let occurrence_ts =
                            advance_days(start_time, parsed.tzid.as_deref(), total_days_offset);
                        // Skip occurrences before DTSTART
                        if occurrence_ts < start_time {
                            continue;
                        }
                        if occurrence_ts > horizon_ts {
                            break;
                        }
                        if let Some(c) = count {
                            if i >= c {
                                break;
                            }
                        }
                        if i >= rrule_limit as u32 {
                            break;
                        }

                        events.push(Event {
                            uid: make_uid(i, &parsed.uid, occurrence_ts),
                            base_uid: parsed.uid.clone(),
                            start_time: occurrence_ts,
                            end_time: occurrence_ts + duration,
                            ..base_event.clone()
                        });
                        i += 1;
                    }

                    week_count += 1;
                    occurrence_horizon =
                        advance_days(start_time, parsed.tzid.as_deref(), week_count * 7);
                }
            }
        }
        Some(RruleFreq::Monthly) => {
            // Monthly: same day of month, every interval months
            let mut current = dtstart;
            let mut i = 0u32;
            while current.timestamp() <= horizon_ts {
                if let Some(c) = count {
                    if i >= c {
                        break;
                    }
                }
                if i >= rrule_limit as u32 {
                    break;
                }

                let occurrence_ts = current.timestamp();
                if occurrence_ts >= start_time {
                    events.push(Event {
                        uid: make_uid(i, &parsed.uid, occurrence_ts),
                        base_uid: parsed.uid.clone(),
                        start_time: occurrence_ts,
                        end_time: occurrence_ts + duration,
                        ..base_event.clone()
                    });
                }

                i += 1;
                // Advance by interval months
                current = advance_months(current, interval);
            }
        }
        Some(RruleFreq::Yearly) => {
            let mut current = dtstart;
            let mut i = 0u32;
            while current.timestamp() <= horizon_ts {
                if let Some(c) = count {
                    if i >= c {
                        break;
                    }
                }
                if i >= rrule_limit as u32 {
                    break;
                }

                let occurrence_ts = current.timestamp();
                if occurrence_ts >= start_time {
                    events.push(Event {
                        uid: make_uid(i, &parsed.uid, occurrence_ts),
                        base_uid: parsed.uid.clone(),
                        start_time: occurrence_ts,
                        end_time: occurrence_ts + duration,
                        ..base_event.clone()
                    });
                }

                i += 1;
                current = advance_years(current, interval);
            }
        }
        None => {
            debug!(
                "Could not parse RRULE '{}', returning base event only",
                rrule_str
            );
            return vec![base_event];
        }
    }

    if events.is_empty() {
        return vec![base_event];
    }

    events
}

/// Advance a UNIX timestamp by N calendar days in the original timezone.
/// This preserves wall-clock time across DST transitions (e.g., a 9am event
/// stays at 9am even when clocks spring forward or fall back).
/// Falls back to simple UTC arithmetic when no TZID is available or resolvable.
fn advance_days(ts: i64, tzid: Option<&str>, days: i64) -> i64 {
    if let Some(tz_str) = tzid {
        if let Some(tz) = resolve_tzid(tz_str) {
            if let Some(dt) = tz.timestamp_opt(ts, 0).earliest() {
                let date = dt.date_naive() + chrono::Duration::days(days);
                let time = dt.time();
                // Try earliest() first, then latest() for spring-forward gaps
                // where the wall-clock time doesn't exist (e.g., 2:00am → 3:00am)
                if let Some(new_dt) = tz
                    .from_local_datetime(&date.and_time(time))
                    .earliest()
                    .or_else(|| tz.from_local_datetime(&date.and_time(time)).latest())
                {
                    return new_dt.timestamp();
                }
            }
        }
    }
    // Fallback: simple UTC arithmetic (no DST issue for UTC)
    ts + days * 86400
}

/// Advance a DateTime by N months, handling month-end overflow (e.g., Jan 31 + 1 month = Feb 28/29).
fn advance_months(dt: chrono::DateTime<Utc>, months: i64) -> chrono::DateTime<Utc> {
    let mut year = dt.year() as i64;
    let mut month = dt.month() as i64 + months;
    while month > 12 {
        month -= 12;
        year += 1;
    }
    while month < 1 {
        month += 12;
        year -= 1;
    }
    let day = dt.day().min(days_in_month(year, month as u32));
    Utc.with_ymd_and_hms(
        year as i32,
        month as u32,
        day,
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
    .single()
    .unwrap_or(dt)
}

/// Advance a DateTime by N years, handling leap day overflow.
fn advance_years(dt: chrono::DateTime<Utc>, years: i64) -> chrono::DateTime<Utc> {
    let year = dt.year() + years as i32;
    let day = if dt.month() == 2 && dt.day() == 29 {
        // Adjust for non-leap years
        if is_leap_year(year) {
            29
        } else {
            28
        }
    } else {
        dt.day()
    };
    Utc.with_ymd_and_hms(year, dt.month(), day, dt.hour(), dt.minute(), dt.second())
        .single()
        .unwrap_or(dt)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year as i32) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum RruleFreq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

fn parse_rrule_freq(rrule: &str) -> Option<RruleFreq> {
    for part in rrule.split(';') {
        if let Some(value) = part.strip_prefix("FREQ=") {
            return match value {
                "DAILY" => Some(RruleFreq::Daily),
                "WEEKLY" => Some(RruleFreq::Weekly),
                "MONTHLY" => Some(RruleFreq::Monthly),
                "YEARLY" => Some(RruleFreq::Yearly),
                _ => None,
            };
        }
    }
    None
}

fn parse_rrule_byday(rrule: &str) -> Vec<String> {
    for part in rrule.split(';') {
        if let Some(value) = part.strip_prefix("BYDAY=") {
            return value.split(',').map(|s| s.trim().to_string()).collect();
        }
    }
    Vec::new()
}

fn parse_rrule_interval(rrule: &str) -> Option<i64> {
    for part in rrule.split(';') {
        if let Some(value) = part.strip_prefix("INTERVAL=") {
            return value.parse().ok();
        }
    }
    None
}

fn parse_rrule_count(rrule: &str) -> Option<u32> {
    for part in rrule.split(';') {
        if let Some(value) = part.strip_prefix("COUNT=") {
            return value.parse().ok();
        }
    }
    None
}

/// Convert a two-letter day abbreviation to a weekday offset (Monday = 0).
/// Returns None for unrecognized or prefixed tokens (e.g., "1MO", "-1FR").
fn day_to_weekday_offset(day: &str) -> Option<i64> {
    match day {
        "MO" => Some(0),
        "TU" => Some(1),
        "WE" => Some(2),
        "TH" => Some(3),
        "FR" => Some(4),
        "SA" => Some(5),
        "SU" => Some(6),
        _ => {
            debug!("Unrecognized BYDAY token '{}', skipping", day);
            None
        }
    }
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

/// Unescape iCal text encoding
fn unescape_ical(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\\N", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

/// Generate minimal iCal VCALENDAR for a new event
pub fn generate_ical_event(
    uid: &str,
    summary: &str,
    start: i64,
    end: i64,
    all_day: bool,
) -> String {
    let start_dt = Utc
        .timestamp_opt(start, 0)
        .single()
        .unwrap_or_else(Utc::now);
    let end_dt = Utc.timestamp_opt(end, 0).single().unwrap_or_else(Utc::now);

    let (start_fmt, end_fmt) = if all_day {
        (
            start_dt.format("%Y%m%d").to_string(),
            end_dt.format("%Y%m%d").to_string(),
        )
    } else {
        (
            start_dt.format("%Y%m%dT%H%M%SZ").to_string(),
            end_dt.format("%Y%m%dT%H%M%SZ").to_string(),
        )
    };

    let dtstart_key = if all_day {
        "DTSTART;VALUE=DATE"
    } else {
        "DTSTART"
    };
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
        assert_eq!(events[0].base_uid, "test-123");
        assert_eq!(events[0].summary, "Test Meeting");
        assert!(!events[0].all_day);
        assert!(events[0].rrule.is_none());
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
    fn test_parse_tzid_datetime() {
        // DTSTART with TZID=America/New_York
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:tzid-test\r\n\
                     SUMMARY:NYC Meeting\r\n\
                     DTSTART;TZID=America/New_York:20240615T090000\r\n\
                     DTEND;TZID=America/New_York:20240615T100000\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].uid, "tzid-test");
        assert_eq!(events[0].tzid, Some("America/New_York".to_string()));
        // Duration should be 1 hour (3600s)
        assert_eq!(events[0].end_time - events[0].start_time, 3600);
        // Verify UTC conversion: 9am EDT (UTC-4) should be 13:00 UTC,
        // so the start_time should correspond to a 13:00 UTC hour
        let start_utc = Utc.timestamp_opt(events[0].start_time, 0).single().unwrap();
        assert_eq!(start_utc.format("%H").to_string(), "13");
    }

    #[test]
    fn test_parse_rrule_daily() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:rrule-daily\r\n\
                     SUMMARY:Daily Standup\r\n\
                     DTSTART:20240615T090000Z\r\n\
                     DTEND:20240615T093000Z\r\n\
                     RRULE:FREQ=DAILY;COUNT=5\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 5);
        // First occurrence keeps the original UID (CalDAV master event)
        assert_eq!(events[0].uid, "rrule-daily");
        assert_eq!(events[0].base_uid, "rrule-daily");
        assert!(!events[0].is_recurring_instance());
        // Subsequent occurrences get a {uid}_{timestamp} suffix
        assert!(events[1].is_recurring_instance());
        // Each occurrence should be 1 day apart
        assert_eq!(events[1].start_time - events[0].start_time, 86400);
    }

    #[test]
    fn test_parse_rrule_weekly() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:rrule-weekly\r\n\
                     SUMMARY:Weekly Team\r\n\
                     DTSTART:20240615T090000Z\r\n\
                     DTEND:20240615T100000Z\r\n\
                     RRULE:FREQ=WEEKLY;COUNT=3\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 3);
        // Each should be 7 days apart
        assert_eq!(events[1].start_time - events[0].start_time, 7 * 86400);
        assert_eq!(events[2].start_time - events[1].start_time, 7 * 86400);
    }

    #[test]
    fn test_parse_rrule_with_byday() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:rrule-byday\r\n\
                     SUMMARY:MWF Gym\r\n\
                     DTSTART:20240610T070000Z\r\n\
                     DTEND:20240610T080000Z\r\n\
                     RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR;COUNT=6\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 6);
    }

    #[test]
    fn test_generate_ical_event() {
        let ical = generate_ical_event("uid-1", "Test Event", 1718438400, 1718442000, false);
        assert!(ical.contains("UID:uid-1"));
        assert!(ical.contains("SUMMARY:Test Event"));
        assert!(ical.contains("BEGIN:VCALENDAR"));
    }

    #[test]
    fn test_extract_tzid() {
        assert_eq!(
            extract_tzid("DTSTART;TZID=America/New_York"),
            Some("America/New_York".to_string())
        );
        assert_eq!(
            extract_tzid("DTSTART;TZID=\"America/New_York\""),
            Some("America/New_York".to_string())
        );
        assert_eq!(extract_tzid("DTSTART"), None);
        assert_eq!(extract_tzid("DTSTART;VALUE=DATE"), None);
    }

    #[test]
    fn test_resolve_tzid() {
        assert!(resolve_tzid("America/New_York").is_some());
        assert!(resolve_tzid("Europe/London").is_some());
        assert!(resolve_tzid("PST").is_some()); // maps to America/Los_Angeles
        assert!(resolve_tzid("/mozilla.org/2024f/America/Chicago").is_some()); // strips prefix
        assert!(resolve_tzid("Invalid/Timezone").is_none());
    }

    #[test]
    fn test_advance_months() {
        let dt = Utc.with_ymd_and_hms(2024, 1, 31, 9, 0, 0).single().unwrap();
        let advanced = advance_months(dt, 1);
        // Jan 31 + 1 month = Feb 28/29 (not Mar 3)
        assert_eq!(advanced.month(), 2);
        assert!(advanced.day() == 28 || advanced.day() == 29);
    }

    #[test]
    fn test_empty_uid_skipped() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     SUMMARY:No UID\r\n\
                     DTSTART:20240615T090000Z\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert!(events.is_empty());
    }

    #[test]
    fn test_no_end_time_defaults_one_hour() {
        let ical = "BEGIN:VCALENDAR\r\n\
                     BEGIN:VEVENT\r\n\
                     UID:no-end\r\n\
                     SUMMARY:One Hour Default\r\n\
                     DTSTART:20240615T090000Z\r\n\
                     END:VEVENT\r\n\
                     END:VCALENDAR\r\n";
        let events = parse_ical_events(ical, "cal1");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].end_time - events[0].start_time, 3600);
    }
}
