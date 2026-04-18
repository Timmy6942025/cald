//! CLI command handlers

use chrono::{Datelike, Local, TimeZone, Timelike};

use crate::caldav::{ical_parse, CalDavClient};
use crate::config;
use crate::db;
use crate::models::Event;

/// Show today's events
pub fn cmd_today() -> Result<(), Box<dyn std::error::Error>> {
    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;
    let events = db::get_today_events(&conn)?;

    if events.is_empty() {
        println!("No events today. 🎉");
        return Ok(());
    }

    let today = Local::now().format("%A, %B %d, %Y").to_string();
    println!("\n  📅 Today — {}\n", today);

    for evt in &events {
        print_event(evt);
    }

    println!();
    Ok(())
}

/// Show this week's events
pub fn cmd_week() -> Result<(), Box<dyn std::error::Error>> {
    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;
    let events = db::get_week_events(&conn)?;

    if events.is_empty() {
        println!("No events this week.");
        return Ok(());
    }

    let now = Local::now();
    let week_start =
        (now - chrono::Duration::days(now.weekday().num_days_from_monday() as i64)).format("%b %d");
    let week_end = (now + chrono::Duration::days(6 - now.weekday().num_days_from_monday() as i64))
        .format("%b %d");

    println!("\n  📅 Week — {} – {}\n", week_start, week_end);

    // Group by day
    let mut current_date = String::new();
    for evt in &events {
        let evt_date = evt.start_local().format("%A, %B %d").to_string();
        if evt_date != current_date {
            current_date = evt_date.clone();
            println!("  {}", evt_date);
            println!("  {}", "─".repeat(40));
        }
        print_event(evt);
    }

    println!();
    Ok(())
}

/// Add a new event
pub fn cmd_add(
    summary: &str,
    start: Option<&str>,
    end: Option<&str>,
    location: Option<&str>,
    calendar: Option<&str>,
    all_day: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    // Input validation
    if summary.trim().is_empty() {
        return Err("Event summary cannot be empty".into());
    }

    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;

    // Parse start time
    let start_ts = match start {
        Some(s) => parse_datetime(s)?,
        None => {
            // Default: next hour
            let now = Local::now();
            let next_hour = now
                .with_minute(0)
                .and_then(|t| t.with_second(0))
                .map(|t: chrono::DateTime<Local>| {
                    if t <= now {
                        t + chrono::Duration::hours(1)
                    } else {
                        t
                    }
                })
                .unwrap_or_else(|| now + chrono::Duration::hours(1));
            next_hour.timestamp()
        }
    };

    // Parse end time (default: 1 hour after start)
    let end_ts = match end {
        Some(e) => {
            let parsed = parse_datetime(e)?;
            if !all_day && parsed <= start_ts {
                return Err("End time must be after start time".into());
            }
            parsed
        }
        None => {
            if all_day {
                start_ts + 86400
            } else {
                start_ts + 3600
            }
        }
    };

    // Find the target calendar
    let calendars = db::get_calendars(&conn)?;
    let target_cal = if let Some(cal_name) = calendar {
        calendars
            .into_iter()
            .find(|c| c.name.to_lowercase() == cal_name.to_lowercase())
            .ok_or_else(|| format!("Calendar '{}' not found", cal_name))?
    } else {
        calendars
            .into_iter()
            .next()
            .ok_or_else(|| "No calendars found. Run `cald sync` first.".to_string())?
    };

    // Generate event
    let uid = uuid::Uuid::new_v4().to_string();
    let ical_data = ical_parse::generate_ical_event(&uid, summary, start_ts, end_ts, all_day);

    let event = Event {
        uid: uid.clone(),
        base_uid: uid.clone(),
        calendar_id: target_cal.id.clone(),
        summary: summary.to_string(),
        description: None,
        location: location.map(|s| s.to_string()),
        start_time: start_ts,
        end_time: end_ts,
        all_day,
        etag: None,
        ical_data,
        rrule: None,
        tzid: None,
        needs_sync: true,
        notified: false,
    };

    // Store locally
    db::upsert_event(&conn, &event)?;

    // Try to push to server immediately
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let client = CalDavClient::new(config::load_config()?)?;
        match client.create_event(&target_cal.url, &event).await {
            Ok(etag) => {
                db::mark_synced(&conn, &uid, &etag)?;
                println!("  ✅ Event created and synced: {}", summary);
            }
            Err(e) => {
                println!(
                    "  ⚠️  Event saved locally (will sync when daemon runs): {}",
                    summary
                );
                println!("     Sync error: {}", e);
            }
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;

    println!("  {} {}", event.format_time_range(), summary);
    if let Some(loc) = location {
        println!("  📍 {}", loc);
    }

    Ok(())
}

/// Delete an event by UID
pub fn cmd_delete(uid: &str, remote: bool) -> Result<(), Box<dyn std::error::Error>> {
    if uid.trim().is_empty() {
        return Err("Event UID cannot be empty".into());
    }

    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;

    // Check if event exists
    let event =
        db::get_event_by_uid(&conn, uid)?.ok_or_else(|| format!("Event '{}' not found", uid))?;

    // If --remote flag or event has an etag, try to delete from server too
    if remote || event.etag.is_some() {
        if let Some(etag) = &event.etag {
            let cal = db::get_calendar_by_id(&conn, &event.calendar_id)?;
            if let Some(cal) = cal {
                let rt = tokio::runtime::Runtime::new()?;
                rt.block_on(async {
                    let client = CalDavClient::new(config::load_config()?)?;
                    match client.delete_event(&cal.url, &event.base_uid, etag).await {
                        Ok(()) => println!("  ✅ Deleted from server: {}", event.summary),
                        Err(e) => {
                            println!(
                                "  ⚠️  Deleted locally but failed to delete from server: {}",
                                e
                            );
                        }
                    }
                    Ok::<(), Box<dyn std::error::Error>>(())
                })?;
            }
        } else if remote {
            println!("  ⚠️  No etag found for event — cannot delete from server (not yet synced)");
        }
    }

    // Delete all instances (for recurring events)
    db::delete_event_by_base_uid(&conn, &event.base_uid)?;
    println!("  🗑️  Deleted event: {}", event.summary);

    Ok(())
}

/// Edit an existing event
pub fn cmd_edit(
    uid: &str,
    summary: Option<&str>,
    start: Option<&str>,
    end: Option<&str>,
    location: Option<&str>,
    remote: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if uid.trim().is_empty() {
        return Err("Event UID cannot be empty".into());
    }

    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;

    let mut event =
        db::get_event_by_uid(&conn, uid)?.ok_or_else(|| format!("Event '{}' not found", uid))?;

    let mut changed = false;

    if let Some(new_summary) = summary {
        if new_summary.trim().is_empty() {
            return Err("Summary cannot be empty".into());
        }
        event.summary = new_summary.to_string();
        changed = true;
    }

    // Parse end time once if provided, so we can validate start against it
    let parsed_end = end.map(parse_datetime).transpose()?;

    if let Some(new_start) = start {
        let new_ts = parse_datetime(new_start)?;
        // Validate against existing (or already-updated) end time
        let effective_end = parsed_end.unwrap_or(event.end_time);
        if !event.all_day && new_ts >= effective_end {
            return Err("Start time must be before end time".into());
        }
        event.start_time = new_ts;
        changed = true;
    }

    if let Some(new_ts) = parsed_end {
        if !event.all_day && new_ts <= event.start_time {
            return Err("End time must be after start time".into());
        }
        event.end_time = new_ts;
        changed = true;
    }

    if let Some(new_location) = location {
        event.location = if new_location.is_empty() {
            None
        } else {
            Some(new_location.to_string())
        };
        changed = true;
    }

    if !changed {
        println!("  No changes specified. Use --summary, --start, --end, or --location.");
        return Ok(());
    }

    // Regenerate iCal data with updated fields
    event.ical_data = ical_parse::generate_ical_event(
        &event.base_uid,
        &event.summary,
        event.start_time,
        event.end_time,
        event.all_day,
    );
    event.needs_sync = true;

    db::upsert_event(&conn, &event)?;

    // Try to push to server if --remote flag or event was previously synced
    if remote || event.etag.is_some() {
        let cal = db::get_calendar_by_id(&conn, &event.calendar_id)?;
        if let Some(cal) = cal {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async {
                let client = CalDavClient::new(config::load_config()?)?;
                match client.create_event(&cal.url, &event).await {
                    Ok(etag) => {
                        db::mark_synced(&conn, &event.uid, &etag)?;
                        println!("  ✅ Updated and synced: {}", event.summary);
                    }
                    Err(e) => {
                        println!("  ⚠️  Updated locally (will sync when daemon runs): {}", e);
                    }
                }
                Ok::<(), Box<dyn std::error::Error>>(())
            })?;
        }
    } else {
        println!("  ✅ Updated locally: {}", event.summary);
        println!("     Use --remote to push to server, or run daemon to sync later.");
    }

    Ok(())
}

/// Search events
pub fn cmd_search(query: &str) -> Result<(), Box<dyn std::error::Error>> {
    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;
    let events = db::search_events(&conn, query)?;

    if events.is_empty() {
        println!("No events matching '{}'.", query);
        return Ok(());
    }

    println!("\n  🔍 Search results for '{}'\n", query);

    for evt in &events {
        print_event(evt);
    }

    println!("  ({} results)\n", events.len());
    Ok(())
}

/// Show daemon/cache status
pub fn cmd_status() -> Result<(), Box<dyn std::error::Error>> {
    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;

    let state = db::get_sync_state(&conn)?;
    let calendars = db::get_calendars(&conn)?;

    println!("\n  ⚙️  CalD Status\n");
    println!("  Last sync:  {}", state.last_sync_formatted());
    println!("  Calendars:  {}", calendars.len());
    println!("  Events:     {}", state.events_cached);

    if !calendars.is_empty() {
        println!("\n  Calendars:");
        for cal in &calendars {
            let color = cal.color.as_deref().unwrap_or("default");
            println!("    • {} ({})", cal.name, color);
        }
    }

    // Show upcoming events count
    let today_events = db::get_today_events(&conn)?;
    let now_ts = Local::now().timestamp();
    let upcoming = today_events
        .iter()
        .filter(|e| e.start_time > now_ts)
        .count();

    println!(
        "\n  Today: {} events ({} upcoming)",
        today_events.len(),
        upcoming
    );

    // Show unsynced events
    let unsynced = db::get_unsynced_events(&conn)?;
    if !unsynced.is_empty() {
        println!(
            "  ⚠️  Unsynced: {} events (run daemon to push)",
            unsynced.len()
        );
    }

    println!();
    Ok(())
}

/// Run a one-time sync
pub fn cmd_sync() -> Result<(), Box<dyn std::error::Error>> {
    let cfg = config::load_config()?;

    println!("  🔄 Syncing with {}...", cfg.server_url);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let client = CalDavClient::new(cfg.clone())?;

        // Discover calendars
        let home_set = client.discover_home_set().await?;
        println!("  📂 Found home-set: {}", home_set);

        let calendars = client.list_calendars(&home_set).await?;
        println!("  📅 Found {} calendars", calendars.len());

        // Open DB
        let db_path = config::db_path();
        let conn = db::open_db(&db_path)?;

        // Store calendars
        for cal in &calendars {
            db::upsert_calendar(&conn, cal)?;
            println!("    • {}", cal.name);
        }

        // Sync events with RRULE expansion
        let mut total = 0;
        for cal in &calendars {
            print!("  Syncing {}...", cal.name);
            match client.sync_calendar_fetch(&cal.url).await {
                Ok(responses) => {
                    let mut cal_count = 0;
                    for resp in &responses {
                        let events = crate::caldav::parse_ical_events_with_limit(
                            &resp.ical_data,
                            &cal.id,
                            cfg.rrule_limit,
                        );
                        if events.len() == 1 && events[0].rrule.is_none() {
                            let mut evt = events.into_iter().next().unwrap();
                            evt.etag = Some(resp.etag.clone());
                            evt.ical_data = resp.ical_data.clone();
                            db::upsert_event_preserving_sync(&conn, &evt)?;
                            cal_count += 1;
                        } else if let Some(base_uid) = events.first().map(|e| e.base_uid.clone()) {
                            let mut expanded = events;
                            for evt in &mut expanded {
                                evt.etag = Some(resp.etag.clone());
                                evt.ical_data = resp.ical_data.clone();
                            }
                            db::replace_event_instances(&conn, &base_uid, &expanded)?;
                            cal_count += expanded.len();
                        }
                    }
                    println!(" {} events", cal_count);
                    total += cal_count;
                }
                Err(e) => {
                    println!(" FAILED: {}", e);
                }
            }
        }

        // Push unsynced events
        let unsynced = db::get_unsynced_events(&conn)?;
        for evt in &unsynced {
            if let Some(cal) = db::get_calendar_by_id(&conn, &evt.calendar_id)? {
                match client.create_event(&cal.url, evt).await {
                    Ok(etag) => {
                        db::mark_synced(&conn, &evt.uid, &etag)?;
                        println!("  ✅ Pushed: {}", evt.summary);
                    }
                    Err(e) => {
                        println!("  ❌ Failed to push '{}': {}", evt.summary, e);
                    }
                }
            }
        }

        // Update sync state
        let now_ts = Local::now().timestamp();
        db::update_sync_state(&conn, now_ts, None)?;

        println!("\n  ✅ Sync complete: {} events cached", total);
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;

    Ok(())
}

/// Run setup wizard
pub fn cmd_setup() -> Result<(), Box<dyn std::error::Error>> {
    println!("\n  🛠️  CalD Setup\n");

    let path = config::create_default_config()?;
    println!("  Config file created: {}", path.display());
    println!();
    println!("  Edit it with your CalDAV credentials:");
    println!("    server_url = \"https://your-cloud.example.com/remote.php/dav\"");
    println!("    username   = \"you@example.com\"");
    println!("    password   = \"\"        # Or set CALD_PASSWORD env var");
    println!();
    println!("  Then run: cald sync");
    println!();

    Ok(())
}

/// Show the next upcoming event (for polybar/waybar)
pub fn cmd_next() -> Result<(), Box<dyn std::error::Error>> {
    let db_path = config::db_path();
    let conn = db::open_db(&db_path)?;

    let today_events = db::get_today_events(&conn)?;
    let now_ts = Local::now().timestamp();
    let upcoming: Vec<&Event> = today_events
        .iter()
        .filter(|e| e.start_time > now_ts)
        .collect();

    if let Some(next) = upcoming.first() {
        let minutes_until = (next.start_time - now_ts) / 60;
        if minutes_until <= 0 {
            // Currently happening
            println!("🔴 {} (now)", next.summary);
        } else if next.all_day {
            println!("📅 {}", next.summary);
        } else if minutes_until < 60 {
            println!("🟡 {} (in {}m)", next.summary, minutes_until);
        } else {
            let hours = minutes_until / 60;
            let mins = minutes_until % 60;
            println!("🟢 {} (in {}h{}m)", next.summary, hours, mins);
        }
    } else {
        println!("📅 No upcoming events");
    }

    Ok(())
}

// ── Helpers ──

fn print_event(evt: &Event) {
    let marker = if evt.is_now() {
        "🔴"
    } else if evt.is_past() {
        "⬜"
    } else if evt.all_day {
        "📅"
    } else {
        "🟢"
    };

    let recurring = if evt.is_recurring_instance() {
        "🔄 "
    } else {
        ""
    };

    println!(
        "  {} {}{}  {}",
        marker,
        recurring,
        evt.format_time_range(),
        evt.summary
    );

    if let Some(loc) = &evt.location {
        println!("       📍 {}", loc);
    }
    if let Some(desc) = &evt.description {
        let short: String = desc.chars().take(80).collect();
        println!(
            "       💬 {}{}",
            short,
            if desc.len() > 80 { "…" } else { "" }
        );
    }
}

/// Parse a datetime string into a UNIX timestamp
/// Supports: "3pm", "3:30pm", "15:00", "2024-06-15 3pm", "tomorrow 9am", "tomorrow", etc.
fn parse_datetime(input: &str) -> Result<i64, Box<dyn std::error::Error>> {
    let input = input.trim().to_lowercase();
    let now = Local::now();
    let today = now.date_naive();

    // "now"
    if input == "now" {
        return Ok(now.timestamp());
    }

    // "tomorrow" optionally with time
    if input.starts_with("tomorrow") {
        let time_part = input.strip_prefix("tomorrow").unwrap().trim();
        let date = (now + chrono::Duration::days(1)).date_naive();
        if time_part.is_empty() {
            let dt = date
                .and_hms_opt(9, 0, 0)
                .and_then(|d| Local.from_local_datetime(&d).earliest())
                .unwrap_or(now);
            return Ok(dt.timestamp());
        }
        return parse_time_on_date(time_part, date);
    }

    // Full ISO date: "2024-06-15" or "2024-06-15 15:00"
    if input.contains('-') && input.len() >= 10 {
        let parts: Vec<&str> = input.splitn(2, ' ').collect();
        let date = chrono::NaiveDate::parse_from_str(parts[0], "%Y-%m-%d")?;
        if parts.len() > 1 {
            return parse_time_on_date(parts[1].trim(), date);
        }
        let dt = date
            .and_hms_opt(9, 0, 0)
            .and_then(|d| Local.from_local_datetime(&d).earliest())
            .unwrap_or(now);
        return Ok(dt.timestamp());
    }

    // Just a time today: "3pm", "15:00", "9:30am"
    parse_time_on_date(&input, today)
}

fn parse_time_on_date(
    time_str: &str,
    date: chrono::NaiveDate,
) -> Result<i64, Box<dyn std::error::Error>> {
    let now = Local::now();

    // Try HH:MM (24h)
    if let Ok(t) = chrono::NaiveTime::parse_from_str(time_str, "%H:%M") {
        let dt = date.and_time(t);
        return Ok(Local
            .from_local_datetime(&dt)
            .earliest()
            .unwrap_or(now)
            .timestamp());
    }

    // Try H:MMam/pm or Ham/pm
    let time_str = time_str.trim();
    let (time_part, ampm) = if let Some(s) = time_str.strip_suffix("am") {
        (s, "am")
    } else if let Some(s) = time_str.strip_suffix("pm") {
        (s, "pm")
    } else if let Some(s) = time_str.strip_suffix("a") {
        (s, "am")
    } else if let Some(s) = time_str.strip_suffix("p") {
        (s, "pm")
    } else {
        (time_str, "")
    };

    let time_part = time_part.trim();

    if time_part.contains(':') {
        let parts: Vec<&str> = time_part.split(':').collect();
        let h: u32 = parts[0].parse()?;
        let m: u32 = parts[1].parse()?;
        let adjusted = adjust_hour(h, ampm);
        let dt = date
            .and_hms_opt(adjusted, m, 0)
            .and_then(|d| Local.from_local_datetime(&d).earliest())
            .unwrap_or(now);
        return Ok(dt.timestamp());
    }

    let mut hour: u32 = time_part.parse()?;
    hour = adjust_hour(hour, ampm);
    let dt = date
        .and_hms_opt(hour, 0, 0)
        .and_then(|d| Local.from_local_datetime(&d).earliest())
        .unwrap_or(now);
    Ok(dt.timestamp())
}

fn adjust_hour(hour: u32, ampm: &str) -> u32 {
    match ampm {
        "am" if hour == 12 => 0,
        "am" => hour,
        "pm" if hour == 12 => 12,
        "pm" => hour + 12,
        _ => hour,
    }
}
