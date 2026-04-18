use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};

/// Application configuration, loaded from ~/.config/cald/config.toml
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// CalDAV server URL (e.g. "https://cloud.example.com/remote.php/dav")
    pub server_url: String,
    /// Username for CalDAV authentication
    pub username: String,
    /// Password or app-specific password
    pub password: String,
    /// Sync interval in seconds (default: 300 = 5 min)
    #[serde(default = "default_sync_interval")]
    pub sync_interval: u64,
    /// Notification lead time in minutes (default: 10)
    #[serde(default = "default_notify_minutes")]
    pub notify_minutes: i64,
    /// Enable desktop notifications (default: true)
    #[serde(default = "default_true")]
    pub notifications: bool,
    /// Calendar names to sync (empty = all)
    #[serde(default)]
    pub calendars: Vec<String>,
    /// Accept self-signed/invalid TLS certificates (for self-hosted servers)
    #[serde(default)]
    pub allow_invalid_certs: bool,
    /// Maximum number of RRULE occurrences to expand per event (default: 100)
    #[serde(default = "default_rrule_limit")]
    pub rrule_limit: usize,
}

fn default_sync_interval() -> u64 {
    300
}
fn default_notify_minutes() -> i64 {
    10
}
fn default_true() -> bool {
    true
}
fn default_rrule_limit() -> usize {
    100
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            username: String::new(),
            password: String::new(),
            sync_interval: 300,
            notify_minutes: 10,
            notifications: true,
            calendars: Vec::new(),
            allow_invalid_certs: false,
            rrule_limit: 100,
        }
    }
}

/// A cached calendar from the CalDAV server
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Calendar {
    pub id: String,
    pub name: String,
    pub url: String,
    pub color: Option<String>,
    pub ctag: Option<String>,
    /// Per-calendar sync token for incremental sync (RFC 6578)
    #[serde(default)]
    pub sync_token: Option<String>,
}

/// A cached calendar event (may be a recurring instance)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// iCal UID (for recurring instances: `{base_uid}_{start_ts}`)
    pub uid: String,
    /// The original iCal UID (same as uid for non-recurring events)
    pub base_uid: String,
    pub calendar_id: String,
    pub summary: String,
    pub description: Option<String>,
    pub location: Option<String>,
    /// Start time as UNIX timestamp (UTC)
    pub start_time: i64,
    /// End time as UNIX timestamp (UTC)
    pub end_time: i64,
    /// Whether this is an all-day event
    pub all_day: bool,
    /// ETag from the server for change detection
    pub etag: Option<String>,
    /// Raw iCal data
    pub ical_data: String,
    /// RRULE string (e.g., "FREQ=WEEKLY;BYDAY=MO,WE,FR"), empty if non-recurring
    pub rrule: Option<String>,
    /// TZID of the original event (e.g., "America/New_York")
    pub tzid: Option<String>,
    /// Locally modified, needs push to server
    pub needs_sync: bool,
    /// Notification already sent for this event instance
    pub notified: bool,
}

impl Event {
    /// Get the start time as a local DateTime
    pub fn start_local(&self) -> DateTime<Local> {
        Local
            .timestamp_opt(self.start_time, 0)
            .single()
            .unwrap_or_else(Local::now)
    }

    /// Get the end time as a local DateTime
    pub fn end_local(&self) -> DateTime<Local> {
        Local
            .timestamp_opt(self.end_time, 0)
            .single()
            .unwrap_or_else(Local::now)
    }

    /// Format the time range for display
    pub fn format_time_range(&self) -> String {
        let start = self.start_local();
        let end = self.end_local();
        if self.all_day {
            if start.date_naive() == end.date_naive() {
                format!("{}", start.format("%Y-%m-%d"))
            } else {
                format!("{} – {}", start.format("%Y-%m-%d"), end.format("%Y-%m-%d"))
            }
        } else if start.date_naive() == end.date_naive() {
            format!(
                "{} {}–{}",
                start.format("%Y-%m-%d"),
                start.format("%H:%M"),
                end.format("%H:%M")
            )
        } else {
            format!(
                "{} – {}",
                start.format("%Y-%m-%d %H:%M"),
                end.format("%Y-%m-%d %H:%M")
            )
        }
    }

    /// Check if this event is currently happening
    pub fn is_now(&self) -> bool {
        let now = Local::now().timestamp();
        now >= self.start_time && now <= self.end_time
    }

    /// Check if this event is in the past
    pub fn is_past(&self) -> bool {
        Local::now().timestamp() > self.end_time
    }

    /// Check if this event is today
    #[allow(dead_code)]
    pub fn is_today(&self) -> bool {
        let today = Local::now().date_naive();
        self.start_local().date_naive() == today || self.end_local().date_naive() == today
    }

    /// Check if this is a recurring event instance (not the original)
    pub fn is_recurring_instance(&self) -> bool {
        self.uid != self.base_uid
    }
}

/// Sync state tracking last successful sync
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncState {
    pub id: i32,
    pub last_sync: Option<i64>,
    pub sync_token: Option<String>,
    pub calendars_found: i32,
    pub events_cached: i32,
}

impl SyncState {
    pub fn last_sync_formatted(&self) -> String {
        match self.last_sync {
            Some(ts) => {
                let dt = Local
                    .timestamp_opt(ts, 0)
                    .single()
                    .unwrap_or_else(Local::now);
                dt.format("%Y-%m-%d %H:%M:%S").to_string()
            }
            None => "Never".to_string(),
        }
    }
}

/// Parsed iCal event data (extracted from raw VCALENDAR)
#[derive(Debug, Clone, Default)]
pub struct ParsedIcalEvent {
    pub uid: String,
    pub summary: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    pub all_day: bool,
    pub rrule: Option<String>,
    pub tzid: Option<String>,
}
