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
}

/// A cached calendar event
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub uid: String,
    pub calendar_id: String,
    pub summary: String,
    pub description: Option<String>,
    pub location: Option<String>,
    /// Start time as UNIX timestamp
    pub start_time: i64,
    /// End time as UNIX timestamp
    pub end_time: i64,
    /// Whether this is an all-day event
    pub all_day: bool,
    /// ETag from the server for change detection
    pub etag: Option<String>,
    /// Raw iCal data
    pub ical_data: String,
    /// Locally modified, needs push to server
    pub needs_sync: bool,
    /// Notification already sent for this event
    pub notified: bool,
}

impl Event {
    /// Get the start time as a local DateTime
    pub fn start_local(&self) -> DateTime<Local> {
        Local.timestamp_opt(self.start_time, 0).single().unwrap_or_else(|| Local::now())
    }

    /// Get the end time as a local DateTime
    pub fn end_local(&self) -> DateTime<Local> {
        Local.timestamp_opt(self.end_time, 0).single().unwrap_or_else(|| Local::now())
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
            format!("{} {}–{}", start.format("%Y-%m-%d"), start.format("%H:%M"), end.format("%H:%M"))
        } else {
            format!("{} – {}", start.format("%Y-%m-%d %H:%M"), end.format("%Y-%m-%d %H:%M"))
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
                let dt = Local.timestamp_opt(ts, 0).single().unwrap_or_else(|| Local::now());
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
}
