use rusqlite::{params, Connection, Result as SqlResult};
use std::path::Path;
use chrono::{Datelike, Local, TimeZone, NaiveDateTime};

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
            calendar_id TEXT NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
            summary TEXT NOT NULL DEFAULT '',
            description TEXT,
            location TEXT,
            start_time INTEGER NOT NULL,
            end_time INTEGER NOT NULL,
            all_day INTEGER NOT NULL DEFAULT 0,
            etag TEXT,
            ical_data TEXT NOT NULL DEFAULT '',
            needs_sync INTEGER NOT NULL DEFAULT 0,
            notified INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_events_time ON events(start_time, end_time);
        CREATE INDEX IF NOT EXISTS idx_events_calendar ON events(calendar_id);
        CREATE INDEX IF NOT EXISTS idx_events_needs_sync ON events(needs_sync);

        CREATE TABLE IF NOT EXISTS sync_state (
            id INTEGER PRIMARY KEY DEFAULT 1,
            last_sync INTEGER,
            sync_token TEXT,
            calendars_found INTEGER DEFAULT 0,
            events_cached INTEGER DEFAULT 0
        );

        INSERT OR IGNORE INTO sync_state (id) VALUES (1);
        "
    )?;
    Ok(())
}

// ── Calendar operations ──

pub fn upsert_calendar(conn: &Connection, cal: &Calendar) -> SqlResult<()> {
    conn.execute(
        "INSERT INTO calendars (id, name, url, color, ctag)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET name=?2, url=?3, color=?4, ctag=?5",
        params![cal.id, cal.name, cal.url, cal.color, cal.ctag],
    )?;
    Ok(())
}

pub fn get_calendars(conn: &Connection) -> SqlResult<Vec<Calendar>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, url, color, ctag FROM calendars ORDER BY name"
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(Calendar {
            id: row.get(0)?,
            name: row.get(1)?,
            url: row.get(2)?,
            color: row.get(3)?,
            ctag: row.get(4)?,
        })
    })?;
    rows.collect()
}

pub fn get_calendar_by_id(conn: &Connection, id: &str) -> SqlResult<Option<Calendar>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, url, color, ctag FROM calendars WHERE id = ?1"
    )?;
    let mut rows = stmt.query_map(params![id], |row| {
        Ok(Calendar {
            id: row.get(0)?,
            name: row.get(1)?,
            url: row.get(2)?,
            color: row.get(3)?,
            ctag: row.get(4)?,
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

// ── Event operations ──

pub fn upsert_event(conn: &Connection, evt: &Event) -> SqlResult<()> {
    upsert_event_inner(conn, evt, false)
}

/// Upsert event from server sync — preserves local needs_sync/notified state
pub fn upsert_event_preserving_sync(conn: &Connection, evt: &Event) -> SqlResult<()> {
    upsert_event_inner(conn, evt, true)
}

fn upsert_event_inner(
    conn: &Connection,
    evt: &Event,
    preserve_sync_state: bool,
) -> SqlResult<()> {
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
        "INSERT INTO events (uid, calendar_id, summary, description, location,
         start_time, end_time, all_day, etag, ical_data, needs_sync, notified)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(uid) DO UPDATE SET
            calendar_id=?2, summary=?3, description=?4, location=?5,
            start_time=?6, end_time=?7, all_day=?8, etag=?9, ical_data=?10,
            needs_sync=CASE WHEN ?11 IS NULL THEN needs_sync ELSE ?11 END,
            notified=CASE WHEN ?12 IS NULL THEN notified ELSE ?12 END",
        params![
            evt.uid, evt.calendar_id, evt.summary, evt.description,
            evt.location, evt.start_time, evt.end_time, evt.all_day as i32,
            evt.etag, evt.ical_data,
            needs_sync_val,
            notified_val,
        ],
    )?;
    Ok(())
}

pub fn get_events_in_range(
    conn: &Connection,
    start: i64,
    end: i64,
) -> SqlResult<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, needs_sync, notified
         FROM events
         WHERE start_time < ?2 AND end_time > ?1
         ORDER BY start_time"
    )?;
    let rows = stmt.query_map(params![start, end], |row| {
        Ok(event_from_row(row))
    })?;
    rows.collect()
}

pub fn get_today_events(conn: &Connection) -> SqlResult<Vec<Event>> {
    let now = Local::now();
    let start_of_day: NaiveDateTime = now.date_naive().and_hms_opt(0, 0, 0).unwrap();
    let end_of_day: NaiveDateTime = now.date_naive().and_hms_opt(23, 59, 59).unwrap();
    let start_ts = Local.from_local_datetime(&start_of_day)
        .earliest()
        .unwrap_or(now)
        .timestamp();
    let end_ts = Local.from_local_datetime(&end_of_day)
        .latest()
        .unwrap_or(now)
        .timestamp();
    get_events_in_range(conn, start_ts, end_ts)
}

/// Compute the Monday 00:00:00 – Sunday 23:59:59 timestamp range for the week
/// containing `now`.
pub fn week_range(now: chrono::DateTime<Local>) -> (i64, i64) {
    let start_of_week: NaiveDateTime = (now - chrono::Duration::days(now.weekday().num_days_from_monday() as i64))
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let end_of_week: NaiveDateTime = (now + chrono::Duration::days(6 - now.weekday().num_days_from_monday() as i64))
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .unwrap();
    let start_ts = Local.from_local_datetime(&start_of_week)
        .earliest()
        .unwrap_or(now)
        .timestamp();
    let end_ts = Local.from_local_datetime(&end_of_week)
        .latest()
        .unwrap_or(now)
        .timestamp();
    (start_ts, end_ts)
}

pub fn get_week_events(conn: &Connection) -> SqlResult<Vec<Event>> {
    let (start_ts, end_ts) = week_range(Local::now());
    get_events_in_range(conn, start_ts, end_ts)
}

pub fn search_events(conn: &Connection, query: &str) -> SqlResult<Vec<Event>> {
    let pattern = format!("%{}%", query);
    let mut stmt = conn.prepare(
        "SELECT uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, needs_sync, notified
         FROM events
         WHERE summary LIKE ?1 OR description LIKE ?1 OR location LIKE ?1
         ORDER BY start_time DESC
         LIMIT 50"
    )?;
    let rows = stmt.query_map(params![pattern], |row| {
        Ok(event_from_row(row))
    })?;
    rows.collect()
}

pub fn get_upcoming_notifiable(conn: &Connection, within_minutes: i64) -> SqlResult<Vec<Event>> {
    let now_ts = Local::now().timestamp();
    let cutoff = now_ts + (within_minutes * 60);
    let mut stmt = conn.prepare(
        "SELECT uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, needs_sync, notified
         FROM events
         WHERE start_time > ?1 AND start_time <= ?2 AND notified = 0 AND all_day = 0
         ORDER BY start_time"
    )?;
    let rows = stmt.query_map(params![now_ts, cutoff], |row| {
        Ok(event_from_row(row))
    })?;
    rows.collect()
}

pub fn mark_notified(conn: &Connection, uid: &str) -> SqlResult<()> {
    conn.execute("UPDATE events SET notified = 1 WHERE uid = ?1", params![uid])?;
    Ok(())
}

pub fn get_unsynced_events(conn: &Connection) -> SqlResult<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT uid, calendar_id, summary, description, location,
                start_time, end_time, all_day, etag, ical_data, needs_sync, notified
         FROM events WHERE needs_sync = 1"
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

#[allow(dead_code)]
pub fn delete_events_by_calendar(conn: &Connection, cal_id: &str) -> SqlResult<usize> {
    conn.execute("DELETE FROM events WHERE calendar_id = ?1", params![cal_id])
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

pub fn update_sync_state(conn: &Connection, last_sync: i64, sync_token: Option<&str>) -> SqlResult<()> {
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
        calendar_id: row.get(1).unwrap_or_default(),
        summary: row.get(2).unwrap_or_default(),
        description: row.get(3).ok(),
        location: row.get(4).ok(),
        start_time: row.get(5).unwrap_or(0),
        end_time: row.get(6).unwrap_or(0),
        all_day: row.get::<_, i32>(7).unwrap_or(0) != 0,
        etag: row.get(8).ok(),
        ical_data: row.get(9).unwrap_or_default(),
        needs_sync: row.get::<_, i32>(10).unwrap_or(0) != 0,
        notified: row.get::<_, i32>(11).unwrap_or(0) != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Timelike};

    /// Helper: build a Local datetime from a fixed YYYY-MM-DD HH:MM string.
    fn local_from_str(s: &str) -> chrono::DateTime<Local> {
        // Parse as a naive datetime then attach the local offset.
        let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M")
            .expect("invalid test datetime");
        Local.from_local_datetime(&naive).earliest().unwrap()
    }

    /// Assert that week_range returns Monday 00:00 .. Sunday 23:59:59 local.
    fn assert_week_is_mon_sun(now: chrono::DateTime<Local>) {
        let (start_ts, end_ts) = week_range(now);
        let start = Local.timestamp_opt(start_ts, 0).single().unwrap();
        let end = Local.timestamp_opt(end_ts, 0).single().unwrap();

        // Start must be Monday
        assert_eq!(
            start.weekday(),
            chrono::Weekday::Mon,
            "week start should be Monday, got {:?} (now={})",
            start.weekday(),
            now
        );
        assert_eq!(start.hour(), 0);
        assert_eq!(start.minute(), 0);

        // End must be Sunday
        assert_eq!(
            end.weekday(),
            chrono::Weekday::Sun,
            "week end should be Sunday, got {:?} (now={})",
            end.weekday(),
            now
        );
        assert_eq!(end.hour(), 23);
        assert_eq!(end.minute(), 59);

        // Span should be exactly 7 days (Mon 00:00 to Mon 00:00) = 604800 s,
        // but we end at Sun 23:59:59 which is 604800 - 1 = 604799 s after start.
        assert_eq!(end_ts - start_ts, 604799);
    }

    #[test]
    fn test_week_range_monday() {
        // Monday itself
        let now = local_from_str("2025-07-07 10:00");
        assert_eq!(now.weekday(), chrono::Weekday::Mon);
        assert_week_is_mon_sun(now);
    }

    #[test]
    fn test_week_range_tuesday() {
        let now = local_from_str("2025-07-08 14:30");
        assert_eq!(now.weekday(), chrono::Weekday::Tue);
        assert_week_is_mon_sun(now);
    }

    #[test]
    fn test_week_range_wednesday() {
        let now = local_from_str("2025-07-09 09:00");
        assert_eq!(now.weekday(), chrono::Weekday::Wed);
        assert_week_is_mon_sun(now);
    }

    #[test]
    fn test_week_range_thursday() {
        let now = local_from_str("2025-07-10 18:45");
        assert_eq!(now.weekday(), chrono::Weekday::Thu);
        assert_week_is_mon_sun(now);
    }

    #[test]
    fn test_week_range_friday() {
        let now = local_from_str("2025-07-11 12:00");
        assert_eq!(now.weekday(), chrono::Weekday::Fri);
        assert_week_is_mon_sun(now);
    }

    #[test]
    fn test_week_range_saturday() {
        let now = local_from_str("2025-07-12 08:15");
        assert_eq!(now.weekday(), chrono::Weekday::Sat);
        assert_week_is_mon_sun(now);
    }

    #[test]
    fn test_week_range_sunday() {
        let now = local_from_str("2025-07-13 22:00");
        assert_eq!(now.weekday(), chrono::Weekday::Sun);
        assert_week_is_mon_sun(now);
    }
}
