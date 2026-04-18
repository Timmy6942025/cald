//! Daemon sync engine — the main background loop

use std::sync::Arc;
use std::sync::Mutex;
use tokio::time::{self, Duration};
use tracing::{debug, error, info, warn};

use crate::caldav::{parse_ical_events_with_limit, CalDavClient};
use crate::config;
use crate::db;
use crate::models::Config;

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

/// Perform a full sync: discover calendars, fetch events, update cache.
/// Uses incremental sync-token when available, falls back to full sync.
async fn do_sync(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
    rrule_limit: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    // Try incremental sync first using sync-token
    let sync_token = {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        db::get_sync_state(&conn_lock)?.sync_token
    };

    if let Some(token) = sync_token {
        info!("Attempting incremental sync with token...");
        match do_incremental_sync(client, conn, &token, rrule_limit).await {
            Ok(count) => return Ok(count),
            Err(e) => {
                // This is expected — incremental sync is not yet implemented.
                // Log at debug level to avoid misleading error messages.
                debug!(
                    "Incremental sync unavailable, falling back to full sync: {}",
                    e
                );
            }
        }
    }

    // Full sync fallback
    do_full_sync(client, conn, rrule_limit).await
}

/// Perform an incremental sync using a sync-token.
///
/// TODO: Many CalDAV servers don't support sync-collection REPORT, so we always
/// fall back to full sync for now. When servers support it, this should:
/// 1. Send a sync-collection REPORT with the stored token
/// 2. Parse the response for changed/deleted hrefs
/// 3. Upsert/delete only the changed events in the DB
/// 4. Store the new sync-token from the response
///
/// Note: The sync_token stored in the DB may be stale or from a server that
/// no longer supports it, so falling back to full sync is expected and not an error.
async fn do_incremental_sync(
    _client: &CalDavClient,
    _conn: &Arc<Mutex<rusqlite::Connection>>,
    _token: &str,
    _rrule_limit: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    // Not yet implemented — caller falls back to full sync automatically
    Err("Incremental sync not yet implemented, full sync required".into())
}

/// Perform a full sync: discover calendars, fetch all events, update cache.
async fn do_full_sync(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
    rrule_limit: usize,
) -> Result<usize, Box<dyn std::error::Error>> {
    // Discover calendar home set (network call, no DB lock)
    let home_set = client.discover_home_set().await?;
    info!("Calendar home-set: {}", home_set);

    // List calendars (network call, no DB lock)
    let calendars = client.list_calendars(&home_set).await?;
    let mut total_events = 0;

    // Store calendars in DB (short lock)
    {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        for cal in &calendars {
            db::upsert_calendar(&conn_lock, cal)?;
        }
    }

    // Sync events for each calendar (network + DB, lock per calendar)
    for cal in &calendars {
        info!("Syncing calendar: {}", cal.name);

        // Fetch from server (no lock needed for network)
        match client.sync_calendar_fetch(&cal.url).await {
            Ok(responses) => {
                // Parse and expand events, then store in DB (short lock)
                let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
                for resp in &responses {
                    let events =
                        parse_ical_events_with_limit(&resp.ical_data, &cal.id, rrule_limit);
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
    }

    // Push any locally-created events to the server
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

    // Try to get a sync-token for incremental sync next time
    let new_token: Option<String> = None; // TODO: fetch from server via PROPFIND

    // Update sync state (short lock)
    {
        let conn_lock = conn.lock().map_err(|e| format!("DB lock error: {}", e))?;
        let now_ts = chrono::Local::now().timestamp();
        db::update_sync_state(&conn_lock, now_ts, new_token.as_deref())?;
    }

    Ok(total_events)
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
