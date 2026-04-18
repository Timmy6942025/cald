use chrono::{Datelike, Local, TimeZone};
use rusqlite::{params, Connection, Result as SqlResult};
use std::path::Path;

use crate::models::{Calendar, Event, SyncState};

/// Open the database, creating it and running migrations if needed
pub fn open_db(path: &Path) -> SqlResult<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    run_migrations(&conn)?;
    Ok(conn)
}

fn run_migrations(conn: &Connection) -> SqlResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS calendars (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            url TEXT NOT NULL,
            color TEXT,
            ctag TEXT
        );

        CREATE TABLE IF NOT EXISTS events (
            uid TEXT PRIMARY KEY,
            base_uid TEXT NOT NULL DEFAULT '',
            calendar_id TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
            summary TEXT NOT NULL DEFAULT '',
            description TEXT,
            location TEXT,
            start_time INTEGER NOT NULL,
            end_time INTEGER NOT NULL,
            all_day INTEGER NOT NULL DEFAULT 0,
            etag TEXT,
            ical_data TEXT NOT NULL DEFAULT '',
            rrule TEXT,
            tzid TEXT,
            needs_sync INTEGER NOT NULL DEFAULT 0,
            notified INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_events_time ON events(start_time, end_time);
        CREATE INDEX IF NOT EXISTS idx_events_calendar ON events(calendar_id);
        CREATE INDEX IF NOT EXISTS idx_events_needs_sync ON events(needs_sync);
        CREATE INDEX IF NOT EXISTS idx_events_base_uid ON events(base_uid);

        CREATE TABLE IF NOT EXISTS sync_state (
            id INTEGER PRIMARY KEY DEFAULT 1,
            last_sync INTEGER,
            sync_token TEXT,
            calendars_found INTEGER DEFAULT 0,
            events_cached INTEGER DEFAULT 0
        );

        INSERT OR IGNORE INTO sync_state (id) VALUES (1);
        ",
    )?;

    // Migration: add base_uid column if missing (upgrade from v0.1)
    let has_base_uid: bool = conn.prepare("SELECT base_uid FROM events LIMIT 0").is_ok();
    if !has_base_uid {
        conn.execute_batch(
            "ALTER TABLE events ADD COLUMN base_uid TEXT NOT NULL DEFAULT '';
             UPDATE events SET base_uid = uid WHERE base_uid = '';
             CREATE INDEX IF NOT EXISTS idx_events_base_uid ON events(base_uid);",
        )?;
    }

    // Migration: add rrule/tzid columns if missing
    let has_rrule: bool = conn.prepare("SELECT rrule FROM events LIMIT 0").is_ok();
    if !has_rrule {
        conn.execute_batch(
            "ALTER TABLE events ADD COLUMN rrule TEXT;
             ALTER TABLE events ADD COLUMN tzid TEXT;",
        )?;
    }

    // Migration: add sync_token column to calendars if missing
    let has_sync_token: bool = conn
        .prepare("SELECT sync_token FROM calendars LIMIT 0")
        .is_ok();
    if !has_sync_token {
        conn.execute_batch("ALTER TABLE calendars ADD COLUMN sync_token TEXT;")?;
    }

    Ok(())
}

// ── Calendar operations ──

pub fn upsert_calendar(conn: &Connection, cal: &Calendar) -> SqlResult<()> {
    conn.execute(
        "INSERT INTO calendars (id, name, url, color, ctag, sync_token)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET name=?2, url=?3, color=?4, ctag=?5, sync_token=?6",
        params![
            cal.id,
            cal.name,
            cal.url,
            cal.color,
            cal.ctag,
            cal.sync_token
        ],
    )?;
    Ok(())
}

pub fn get_calendars(conn: &Connection) -> SqlResult<Vec<Calendar>> {
    let mut stmt =
        conn.prepare("SELECT id, name, url, color, ctag, sync_token FROM calendars ORDER BY name")?;
    let rows = stmt.query_map([], |row| {
        Ok(Calendar {
            id: row.get(0)?,
            name: row.get(1)?,
            url: row.get(2)?,
            color: row.get(3)?,
            ctag: row.get(4)?,
            sync_token: row.get(5)?,
        })
    })?;
    rows.collect()
}

pub fn get_calendar_by_id(conn: &Connection, id: &str) -> SqlResult<Option<Calendar>> {
    let mut stmt =
        conn.prepare("SELECT id, name, url, color, ctag, sync_token FROM calendars WHERE id = ?1")?;
    let mut rows = stmt.query_map(params![id], |row| {
        Ok(Calendar {
            id: row.get(0)?,
            name: row.get(1)?,
            url: row.get(2)?,
            color: row.get(3)?,
            ctag: row.get(4)?,
            sync_token: row.get(5)?,
        })
    })?;
    match rows.next() {
        Some(row) => Ok(Some(row?)),
        None => Ok(None),
    }
}

#[allow(dead_code)]
pub fn delete_calendar(conn: &Connection, id: &str) -> SqlResult<()> {
    conn.execute("DELETE FROM calendars WHERE id = ?1", params![id])?;
    Ok(())
}

/// Update only the sync_token for a specific calendar
pub fn update_calendar_sync_token(
    conn: &Connection,
    cal_id: &str,
    token: Option<&str>,
) -> SqlResult<()> {
    conn.execute(
        "UPDATE calendars SET sync_token = ?1 WHERE id = ?2",
        params![token, cal_id],
    )?;
    Ok(())
}

// ── Event operations ──

pub fn upsert_event(conn: &Connection, evt: &Event) -> SqlResult<()> {
    upsert_event_inner(conn, evt, false)
}

/// Upsert event from server sync — preserves local needs_sync/notified state
pub fn upsert_event_preserving_sync(conn: &Connection, evt: &Event) -> SqlResult<()> {
    upsert_event_inner(conn, evt, true)
}

fn upsert_event_inner(conn: &Connection, evt: &Event, preserve_sync_state: bool) -> SqlResult<()> {
    // When preserve_sync_state is true (server sync), pass NULL for needs_sync/notified
    // so the CASE expression keeps existing local values.
    // When false (local edit), pass the actual values.
    let needs_sync_val: Option<i32> = if preserve_sync_state {
        None
    } else {
        Some(evt.needs_sync as i32)
    };
    let notified_val: Option<i32> = if preserve_sync_state {
        None
    } else {
        Some(evt.notified as i32)
    };

    conn.execute(
        "INSERT INTO events (uid, base_uid, calendar_id, summary, description, location,
         start_time, end_time, all_day, etag, ical_data, rrule, tzid, needs_sync, notified)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(uid) DO UPDATE SET
            base_uid=?2, calendar_id=?3, summary=?4, description=?5, location=?6,
            start_time=?7, end_time=?8, all_day=?9, etag=?10, ical_data=?11,
            rrule=?12, tzid=?13,
            needs_sync=CASE WHEN ?14 IS NULL THEN needs_sync ELSE ?14 END,
            notified=CASE WHEN ?15 IS NULL THEN notified ELSE ?15 END",
        params![
            evt.uid,
            evt.base_uid,
            evt.calendar_id,
            evt.summary,
            evt.description,
            evt.location,
            evt.start_time,
            evt.end_time,
            evt.all_day as i32,
            evt.etag,
            evt.ical_data,
            evt.rrule,
            evt.tzid,
            needs_sync_val,
            notified_val,
        ],
    )?;
    Ok(())
}

/// Delete all recurring instances for a base UID, then upsert new ones.
/// Used during sync to refresh expanded RRULE instances.
/// Preserves both `notified` and `needs_sync` flags from existing instances.
pub fn replace_event_instances(
    conn: &Connection,
    base_uid: &str,
    new_events: &[Event],
) -> SqlResult<()> {
    // Collect existing notified and needs_sync states before deleting
    let mut notified_map: std::collections::HashMap<String, bool> =
        std::collections::HashMap::new();
    let mut needs_sync_map: std::collections::HashMap<String, bool> =
        std::collections::HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT uid, notified, needs_sync FROM events WHERE base_uid = ?1")?;
        let rows = stmt.query_map(params![base_uid], |row| {
            let uid: String = row.get(0)?;
            let notified: i32 = row.get(1)?;
            let needs_sync: i32 = row.get(2)?;
            Ok((uid, notified != 0, needs_sync != 0))
        })?;
        for (uid, notified, needs_sync) in rows.filter_map(|r| r.ok()) {
            notified_map.insert(uid.clone(), notified);
            needs_sync_map.insert(uid, needs_sync);
        }
    }

    // Delete all instances with this base_uid
    conn.execute("DELETE FROM events WHERE base_uid = ?1", params![base_uid])?;

    // Insert new instances, preserving notified and needs_sync state
    for evt in new_events {
        let mut evt = evt.clone();
        if let Some(&notified) = notified_map.get(&evt.uid) {
            evt.notified = notified;
        }
        if let Some(&needs_sync) = needs_sync_map.get(&evt.uid) {
            evt.needs_sync = needs_sync;
        }
        upsert_event(conn, &evt)?;
    }

    Ok(())
}

pub fn get_events_in_range(conn: &Connection, start: i64, end: i64) -> SqlResult<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT uid, base_uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, rrule, tzid, needs_sync, notified
         FROM events
         WHERE start_time < ?2 AND end_time > ?1
         ORDER BY start_time",
    )?;
    let rows = stmt.query_map(params![start, end], |row| Ok(event_from_row(row)))?;
    rows.collect()
}

pub fn get_today_events(conn: &Connection) -> SqlResult<Vec<Event>> {
    let now = Local::now();
    let start_of_day = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).earliest())
        .unwrap_or(now);
    let end_of_day = now
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .and_then(|dt| Local.from_local_datetime(&dt).latest())
        .unwrap_or(now);
    get_events_in_range(conn, start_of_day.timestamp(), end_of_day.timestamp())
}

pub fn get_week_events(conn: &Connection) -> SqlResult<Vec<Event>> {
    let now = Local::now();
    let week_start = now - chrono::Duration::days(now.weekday().num_days_from_monday() as i64);
    let week_end = now + chrono::Duration::days(6 - now.weekday().num_days_from_monday() as i64);

    let start_of_week = week_start
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).earliest())
        .unwrap_or(now);
    let end_of_week = week_end
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .and_then(|dt| Local.from_local_datetime(&dt).latest())
        .unwrap_or(now);
    get_events_in_range(conn, start_of_week.timestamp(), end_of_week.timestamp())
}

pub fn search_events(conn: &Connection, query: &str) -> SqlResult<Vec<Event>> {
    let pattern = format!("%{}%", query);
    let mut stmt = conn.prepare(
        "SELECT uid, base_uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, rrule, tzid, needs_sync, notified
         FROM events
         WHERE summary LIKE ?1 OR description LIKE ?1 OR location LIKE ?1
         ORDER BY start_time DESC
         LIMIT 50",
    )?;
    let rows = stmt.query_map(params![pattern], |row| Ok(event_from_row(row)))?;
    rows.collect()
}

/// Get events for the next N days (for the TUI "Upcoming" view)
pub fn get_upcoming_events(conn: &Connection, days: i64) -> SqlResult<Vec<Event>> {
    let now = Local::now();
    let start_of_day = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).earliest())
        .unwrap_or(now);
    let end_range = (now + chrono::Duration::days(days))
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .and_then(|dt| Local.from_local_datetime(&dt).latest())
        .unwrap_or(now);
    get_events_in_range(conn, start_of_day.timestamp(), end_range.timestamp())
}

pub fn get_upcoming_notifiable(conn: &Connection, within_minutes: i64) -> SqlResult<Vec<Event>> {
    let now_ts = Local::now().timestamp();
    let cutoff = now_ts + (within_minutes * 60);
    let mut stmt = conn.prepare(
        "SELECT uid, base_uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, rrule, tzid, needs_sync, notified
         FROM events
         WHERE start_time > ?1 AND start_time <= ?2 AND notified = 0 AND all_day = 0
         ORDER BY start_time",
    )?;
    let rows = stmt.query_map(params![now_ts, cutoff], |row| Ok(event_from_row(row)))?;
    rows.collect()
}

pub fn get_event_by_uid(conn: &Connection, uid: &str) -> SqlResult<Option<Event>> {
    let mut stmt = conn.prepare(
        "SELECT uid, base_uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, rrule, tzid, needs_sync, notified
         FROM events WHERE uid = ?1",
    )?;
    let mut rows = stmt.query_map(params![uid], |row| Ok(event_from_row(row)))?;
    match rows.next() {
        Some(row) => Ok(Some(row?)),
        None => Ok(None),
    }
}

pub fn mark_notified(conn: &Connection, uid: &str) -> SqlResult<()> {
    conn.execute(
        "UPDATE events SET notified = 1 WHERE uid = ?1",
        params![uid],
    )?;
    Ok(())
}

pub fn get_unsynced_events(conn: &Connection) -> SqlResult<Vec<Event>> {
    // Only return base events (not recurring instances) that need sync
    let mut stmt = conn.prepare(
        "SELECT uid, base_uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, rrule, tzid, needs_sync, notified
         FROM events WHERE needs_sync = 1 AND uid = base_uid",
    )?;
    let rows = stmt.query_map([], |row| Ok(event_from_row(row)))?;
    rows.collect()
}

pub fn mark_synced(conn: &Connection, uid: &str, etag: &str) -> SqlResult<()> {
    conn.execute(
        "UPDATE events SET needs_sync = 0, etag = ?1 WHERE uid = ?2",
        params![etag, uid],
    )?;
    Ok(())
}

#[allow(dead_code)]
pub fn delete_event(conn: &Connection, uid: &str) -> SqlResult<()> {
    conn.execute("DELETE FROM events WHERE uid = ?1", params![uid])?;
    Ok(())
}

/// Delete all instances of a recurring event (by base_uid)
pub fn delete_event_by_base_uid(conn: &Connection, base_uid: &str) -> SqlResult<usize> {
    conn.execute("DELETE FROM events WHERE base_uid = ?1", params![base_uid])
}

#[allow(dead_code)]
pub fn delete_events_by_calendar(conn: &Connection, cal_id: &str) -> SqlResult<usize> {
    conn.execute("DELETE FROM events WHERE calendar_id = ?1", params![cal_id])
}

/// Delete events matching a list of server hrefs.
/// Each href typically ends with `/{uid}.ics`, so we extract the UID and delete by it.
/// Returns the total number of rows deleted.
pub fn delete_events_by_hrefs(
    conn: &Connection,
    hrefs: &[String],
    cal_id: &str,
) -> SqlResult<usize> {
    let mut total = 0;
    for href in hrefs {
        // Extract UID from href: the last path segment without .ics extension
        let uid = extract_uid_from_href(href);
        // Delete by base_uid to catch all recurring instances too
        let count = conn.execute(
            "DELETE FROM events WHERE (uid = ?1 OR base_uid = ?1) AND calendar_id = ?2",
            params![uid, cal_id],
        )?;
        total += count;
    }
    Ok(total)
}

/// Extract an event UID from a CalDAV href.
/// Hrefs typically look like `/path/to/calendar/eventuid.ics`
fn extract_uid_from_href(href: &str) -> String {
    let path = href.trim_end_matches('/');
    if let Some(slash) = path.rfind('/') {
        let segment = &path[slash + 1..];
        segment.strip_suffix(".ics").unwrap_or(segment).to_string()
    } else {
        href.strip_suffix(".ics").unwrap_or(href).to_string()
    }
}

// ── Sync state operations ──

pub fn get_sync_state(conn: &Connection) -> SqlResult<SyncState> {
    let mut stmt = conn.prepare(
        "SELECT id, last_sync, sync_token, calendars_found, events_cached FROM sync_state WHERE id = 1"
    )?;
    let mut rows = stmt.query_map([], |row| {
        Ok(SyncState {
            id: row.get(0)?,
            last_sync: row.get(1)?,
            sync_token: row.get(2)?,
            calendars_found: row.get(3)?,
            events_cached: row.get(4)?,
        })
    })?;
    match rows.next() {
        Some(row) => row,
        None => Err(rusqlite::Error::QueryReturnedNoRows),
    }
}

pub fn update_sync_state(
    conn: &Connection,
    last_sync: i64,
    sync_token: Option<&str>,
) -> SqlResult<()> {
    let cal_count: i64 = conn.query_row("SELECT COUNT(*) FROM calendars", [], |r| r.get(0))?;
    let evt_count: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
    conn.execute(
        "UPDATE sync_state SET last_sync = ?1, sync_token = ?2, calendars_found = ?3, events_cached = ?4 WHERE id = 1",
        params![last_sync, sync_token, cal_count, evt_count],
    )?;
    Ok(())
}

#[allow(dead_code)]
pub fn reset_notifications(conn: &Connection) -> SqlResult<()> {
    // Reset notified flag for events that haven't started yet
    let now_ts = Local::now().timestamp();
    conn.execute(
        "UPDATE events SET notified = 0 WHERE start_time > ?1 AND notified = 1",
        params![now_ts],
    )?;
    Ok(())
}

// ── Helper ──

fn event_from_row(row: &rusqlite::Row<'_>) -> Event {
    Event {
        uid: row.get(0).unwrap_or_default(),
        base_uid: row.get(1).unwrap_or_default(),
        calendar_id: row.get(2).unwrap_or_default(),
        summary: row.get(3).unwrap_or_default(),
        description: row.get(4).ok(),
        location: row.get(5).ok(),
        start_time: row.get(6).unwrap_or(0),
        end_time: row.get(7).unwrap_or(0),
        all_day: row.get::<_, i32>(8).unwrap_or(0) != 0,
        etag: row.get(9).ok(),
        ical_data: row.get(10).unwrap_or_default(),
        rrule: row.get(11).ok(),
        tzid: row.get(12).ok(),
        needs_sync: row.get::<_, i32>(13).unwrap_or(0) != 0,
        notified: row.get::<_, i32>(14).unwrap_or(0) != 0,
    }
}
