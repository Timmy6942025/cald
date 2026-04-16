//! Daemon sync engine — the main background loop

use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{self, Duration};
use tracing::{error, info};

use crate::caldav::{parse_ical_events, CalDavClient};
use crate::config;
use crate::db;
use crate::models::Config;

/// Run the daemon main loop
pub async fn run_daemon(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    info!("CalD daemon starting...");
    info!("Server: {}", config.server_url);
    info!("Sync interval: {}s", config.sync_interval);
    info!("Notify before: {} min", config.notify_minutes);

    // Open database
    let db_path = config::db_path();
    let conn = Arc::new(Mutex::new(db::open_db(&db_path)?));

    // Create CalDAV client
    let client = CalDavClient::new(config.clone())?;

    // Initial sync
    info!("Running initial sync...");
    match do_sync(&client, &conn).await {
        Ok(count) => info!("Initial sync complete: {} events cached", count),
        Err(e) => error!("Initial sync failed: {}", e),
    }

    // Main loop with two timers
    let sync_interval = Duration::from_secs(config.sync_interval);
    let notify_interval = Duration::from_secs(60); // Check notifications every minute
    let mut sync_timer = time::interval(sync_interval);
    let mut notify_timer = time::interval(notify_interval);

    info!("Daemon is running. Press Ctrl+C to stop.");

    loop {
        tokio::select! {
            // Periodic sync
            _ = sync_timer.tick() => {
                match do_sync(&client, &conn).await {
                    Ok(count) => info!("Sync complete: {} events", count),
                    Err(e) => error!("Sync failed: {}", e),
                }
            }
            // Periodic notification check
            _ = notify_timer.tick() => {
                if config.notifications {
                    if let Err(e) = do_notify(&conn, config.notify_minutes).await {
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

/// Perform a full sync: discover calendars, fetch events, update cache
async fn do_sync(
    client: &CalDavClient,
    conn: &Arc<Mutex<rusqlite::Connection>>,
) -> Result<usize, Box<dyn std::error::Error>> {
    // Discover calendar home set (no DB lock needed for network calls)
    let home_set = client.discover_home_set().await?;
    info!("Calendar home-set: {}", home_set);

    // List calendars (network call, no DB lock)
    let calendars = client.list_calendars(&home_set).await?;
    let mut total_events = 0;

    // Store calendars in DB (short lock)
    {
        let conn_lock = conn.lock().await;
        for cal in &calendars {
            db::upsert_calendar(&conn_lock, cal)?;
        }
    }

    // Sync events for each calendar (network + DB, lock per calendar)
    for cal in &calendars {
        info!("Syncing calendar: {}", cal.name);

        // Fetch from server (no lock)
        match client.sync_calendar_fetch(&cal.url).await {
            Ok(responses) => {
                // Store in DB (short lock)
                let conn_lock = conn.lock().await;
                for resp in &responses {
                    let events = parse_ical_events(&resp.ical_data, &cal.id);
                    for mut evt in events {
                        evt.etag = Some(resp.etag.clone());
                        evt.ical_data = resp.ical_data.clone();
                        db::upsert_event_preserving_sync(&conn_lock, &evt)?;
                        total_events += 1;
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
    // Read unsynced (short lock), then push each (no lock for network), then mark (short lock)
    let unsynced = {
        let conn_lock = conn.lock().await;
        db::get_unsynced_events(&conn_lock)?
    };
    for evt in &unsynced {
        let cal_opt = {
            let conn_lock = conn.lock().await;
            db::get_calendar_by_id(&conn_lock, &evt.calendar_id)?
        };
        if let Some(cal) = cal_opt {
            match client.create_event(&cal.url, evt).await {
                Ok(etag) => {
                    let conn_lock = conn.lock().await;
                    db::mark_synced(&conn_lock, &evt.uid, &etag)?;
                    info!("Pushed event '{}' to server", evt.summary);
                }
                Err(e) => {
                    error!("Failed to push event '{}': {}", evt.summary, e);
                }
            }
        }
    }

    // Update sync state (short lock)
    {
        let conn_lock = conn.lock().await;
        let now_ts = chrono::Local::now().timestamp();
        db::update_sync_state(&conn_lock, now_ts, None)?;
    }

    Ok(total_events)
}

/// Check for upcoming events and send notifications
async fn do_notify(
    conn: &Arc<Mutex<rusqlite::Connection>>,
    within_minutes: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    let conn_lock = conn.lock().await;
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
