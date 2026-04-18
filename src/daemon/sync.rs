//! Daemon sync engine — the main background loop

use std::sync::Arc;
use std::sync::Mutex;
use tokio::time::{self, Duration};
use tracing::{debug, error, info, warn};

use crate::caldav::{parse_ical_events_with_limit, CalDavClient};
use crate::config;
use crate::db;
use crate::models::{Calendar, Config};

/// Maximum number of retry attempts for failed syncs
const MAX_RETRIES: u32 = 3;

/// Base delay for exponential backoff on retry (seconds)
const RETRY_BASE_DELAY_SECS: u64 = 30;

/// Run the daemon main loop
pub async fn run_daemon(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    info!("CalD daemon starting...");
    info!("Server: {}", config.server_url);
    info!("Sync interval: {}s", config.sync_interval);
    info!("Notify before: {} min", config.notify_minutes);

    // Open database — use std::sync::Mutex for synchronous rusqlite access
    let db_path = config::db_path();
    let conn = Arc::new(Mutex::new(db::open_db(&db_path)?));

    // Create CalDAV client
    let client = CalDavClient::new(config.clone())?;

    // Initial sync with retry
    let mut retry_count = 0u32;
    loop {
        match do_sync(&client, &conn, config.rrule_limit).await {
            Ok(count) => {
                info!("Initial sync complete: {} events cached", count);
                break;
            }
            Err(e) => {
                retry_count += 1;
                if retry_count >= MAX_RETRIES {
                    error!("Initial sync failed after {} retries: {}", MAX_RETRIES, e);
                    break;
                }
                let delay = RETRY_BASE_DELAY_SECS * 2u64.pow(retry_count - 1);
                warn!(
                    "Initial sync failed (attempt {}): {}. Retrying in {}s...",
                    retry_count, e, delay
                );
                time::sleep(Duration::from_secs(delay)).await;
            }
        }
    }

    // Main loop with two timers
    let sync_interval = Duration::from_secs(config.sync_interval);
    let notify_interval = Duration::from_secs(60);
    let mut sync_timer = time::interval(sync_interval);
    let mut notify_timer = time::interval(notify_interval);
    let mut consecutive_failures = 0u32;

    info!("Daemon is running. Press Ctrl+C to stop.");

    loop {
        tokio::select! {
            // Periodic sync
            _ = sync_timer.tick() => {
                match do_sync(&client, &conn, config.rrule_limit).await {
                    Ok(count) => {
                        info!("Sync complete: {} events", count);
                        consecutive_failures = 0;
                    }
                    Err(e) => {
                        consecutive_failures += 1;
                        if consecutive_failures >= MAX_RETRIES {
                            error!("Sync failed {} times consecutively: {}", consecutive_failures, e);
                            consecutive_failures = 0; // Reset after reporting
                        } else {
                            warn!("Sync failed (attempt {}): {}", consecutive_failures, e);
                        }
                    }
                }
            }
            // Periodic notification check
            _ = notify_timer.tick() => {
                if config.notifications {
                    if let Err(e) = do_notify(&conn, config.notify_minutes) {
                        error!("Notification check failed: {}", e);
                    }
                }
            }
            // Graceful shutdown on Ctrl+C
            _ = tokio::signal::ctrl_c() => {
                info!("Shutting down daemon...");
                break;
            }
        }
    }

    info!("CalD daemon stopped.");
    Ok(())
}

/// Perform a sync: try incremental per-calendar, fall back to full sync per-calendar.
///
/// For each calendar, if we have a stored sync-token, we attempt an incremental
/// sync-collection REPORT (RFC 6578). If the token is stale/invalid or the server
/// doesn't support sync-collection, we fall back to a full fetch for that calendar.
async fn do_sync(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
    rrule_limit: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    // Discover calendar home set (network call, no DB lock)
    let home_set = client.discover_home_set().await?;
    info!("Calendar home-set: {}", home_set);

    // List calendars from server (network call, no DB lock)
    let server_calendars = client.list_calendars(&home_set).await?;

    // Load existing calendars from DB to get stored sync-tokens
    let db_calendars: Vec<Calendar> = {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        db::get_calendars(&conn_lock)?
    };

    // Merge server calendars into DB (preserving sync-tokens from existing records)
    {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        for cal in &server_calendars {
            // Preserve existing sync_token if the calendar already exists
            let existing_token = db_calendars
                .iter()
                .find(|c| c.id == cal.id)
                .and_then(|c| c.sync_token.clone());
            let cal_with_token = Calendar {
                sync_token: existing_token,
                ..cal.clone()
            };
            db::upsert_calendar(&conn_lock, &cal_with_token)?;
        }
    }

    let mut total_events = 0usize;

    // Sync each calendar — try incremental first, fall back to full
    for cal in &server_calendars {
        let stored_token = db_calendars
            .iter()
            .find(|c| c.id == cal.id)
            .and_then(|c| c.sync_token.clone());

        if let Some(token) = stored_token {
            let token_preview: String = token.chars().take(20).collect();
            info!(
                "Attempting incremental sync for '{}' (token: {}...)",
                cal.name, token_preview
            );

            match do_incremental_sync(client, conn, cal, &token, rrule_limit).await {
                Ok(count) => {
                    info!("  Incremental sync: {} changes applied", count);
                    total_events += count;
                    continue;
                }
                Err(e) => {
                    // Token may be stale, or server may not support sync-collection.
                    // This is normal — fall back to full sync for this calendar.
                    debug!(
                        "Incremental sync failed for '{}', falling back to full: {}",
                        cal.name, e
                    );
                }
            }
        }

        // Full sync fallback for this calendar
        info!("Full sync for calendar: {}", cal.name);
        let count = do_full_calendar_sync(client, conn, cal, rrule_limit).await?;
        total_events += count;
    }

    // Push any locally-created events to the server
    push_unsynced_events(client, conn).await?;

    // Update global sync state timestamp
    {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        let now_ts = chrono::Local::now().timestamp();
        // No longer using global sync_token — tokens are per-calendar
        db::update_sync_state(&conn_lock, now_ts, None)?;
    }

    Ok(total_events)
}

/// Perform an incremental sync for a single calendar using sync-collection (RFC 6578).
///
/// 1. Send a sync-collection REPORT with the stored token
/// 2. Parse the response for changed/deleted items and new sync-token
/// 3. Upsert changed events, delete removed events
/// 4. Store the new sync-token on the calendar
async fn do_incremental_sync(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
    cal: &Calendar,
    token: &str,
    rrule_limit: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    let result = client.sync_collection(&cal.url, token).await?;

    let mut change_count = 0usize;

    // Process changed/added events (short DB lock)
    {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;

        for resp in &result.changed {
            let events = parse_ical_events_with_limit(&resp.ical_data, &cal.id, rrule_limit);
            if events.len() == 1 && events[0].rrule.is_none() {
                // Non-recurring: simple upsert
                let mut evt = events.into_iter().next().unwrap();
                evt.etag = Some(resp.etag.clone());
                evt.ical_data = resp.ical_data.clone();
                db::upsert_event_preserving_sync(&conn_lock, &evt)?;
                change_count += 1;
            } else if let Some(base_uid) = events.first().map(|e| e.base_uid.clone()) {
                // Recurring: replace all instances for this base UID
                let mut expanded = events;
                for evt in &mut expanded {
                    evt.etag = Some(resp.etag.clone());
                    evt.ical_data = resp.ical_data.clone();
                }
                db::replace_event_instances(&conn_lock, &base_uid, &expanded)?;
                change_count += expanded.len();
            }
        }

        // Process deleted events
        if !result.deleted_hrefs.is_empty() {
            let deleted = db::delete_events_by_hrefs(&conn_lock, &result.deleted_hrefs, &cal.id)?;
            change_count += deleted;
            debug!("  Deleted {} event instances", deleted);
        }

        // Store new sync-token on the calendar
        if let Some(new_token) = &result.sync_token {
            db::update_calendar_sync_token(&conn_lock, &cal.id, Some(new_token.as_str()))?;
        }
    }

    Ok(change_count)
}

/// Perform a full sync for a single calendar: fetch all events, update cache.
/// Also fetches and stores a sync-token for future incremental syncs.
async fn do_full_calendar_sync(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
    cal: &Calendar,
    rrule_limit: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut total_events = 0usize;

    // Fetch from server (no lock needed for network)
    match client.sync_calendar_fetch(&cal.url).await {
        Ok(responses) => {
            // Parse and expand events, then store in DB (short lock)
            let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
            for resp in &responses {
                let events = parse_ical_events_with_limit(&resp.ical_data, &cal.id, rrule_limit);
                if events.len() == 1 && events[0].rrule.is_none() {
                    // Non-recurring: simple upsert
                    let mut evt = events.into_iter().next().unwrap();
                    evt.etag = Some(resp.etag.clone());
                    evt.ical_data = resp.ical_data.clone();
                    db::upsert_event_preserving_sync(&conn_lock, &evt)?;
                    total_events += 1;
                } else if let Some(base_uid) = events.first().map(|e| e.base_uid.clone()) {
                    // Recurring: replace all instances for this base UID
                    let mut expanded = events;
                    for evt in &mut expanded {
                        evt.etag = Some(resp.etag.clone());
                        evt.ical_data = resp.ical_data.clone();
                    }
                    db::replace_event_instances(&conn_lock, &base_uid, &expanded)?;
                    total_events += expanded.len();
                }
            }
            info!("  {} events synced", responses.len());
        }
        Err(e) => {
            error!("  Failed to sync {}: {}", cal.name, e);
        }
    }

    // Fetch sync-token for this calendar (for incremental sync next time)
    match client.get_sync_token(&cal.url).await {
        Ok(Some(token)) => {
            let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
            db::update_calendar_sync_token(&conn_lock, &cal.id, Some(token.as_str()))?;
            debug!("  Stored sync-token for '{}'", cal.name);
        }
        Ok(None) => {
            debug!("  No sync-token available for '{}'", cal.name);
        }
        Err(e) => {
            debug!("  Could not fetch sync-token for '{}': {}", cal.name, e);
        }
    }

    Ok(total_events)
}

/// Push any locally-created/modified events to the server.
async fn push_unsynced_events(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let unsynced = {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        db::get_unsynced_events(&conn_lock)?
    };

    for evt in &unsynced {
        let cal_opt = {
            let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
            db::get_calendar_by_id(&conn_lock, &evt.calendar_id)?
        };
        if let Some(cal) = cal_opt {
            match client.create_event(&cal.url, evt).await {
                Ok(etag) => {
                    let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
                    db::mark_synced(&conn_lock, &evt.uid, &etag)?;
                    info!("Pushed event '{}' to server", evt.summary);
                }
                Err(e) => {
                    error!("Failed to push event '{}': {}", evt.summary, e);
                }
            }
        }
    }

    Ok(())
}

/// Check for upcoming events and send notifications
fn do_notify(
    conn: &Arc<Mutex<rusqlite::Connection>>,
    within_minutes: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
    let events = db::get_upcoming_notifiable(&conn_lock, within_minutes)?;

    for evt in &events {
        let minutes_until = (evt.start_time - chrono::Local::now().timestamp()) / 60;
        let msg = if minutes_until <= 0 {
            format!("🔴 NOW: {}", evt.summary)
        } else if minutes_until == 1 {
            format!("🟡 In 1 minute: {}", evt.summary)
        } else {
            format!("🟡 In {} minutes: {}", minutes_until, evt.summary)
        };

        // Add location if available
        let body = match &evt.location {
            Some(loc) => format!("{}\n📍 {}", msg, loc),
            None => msg,
        };

        if let Err(e) = crate::daemon::notify::send_notification(&evt.summary, &body) {
            error!("Failed to send notification: {}", e);
        }

        db::mark_notified(&conn_lock, &evt.uid)?;
    }

    Ok(())
}
