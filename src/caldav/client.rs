//! CalDAV HTTP client using reqwest

use chrono::{Local, TimeZone};
use reqwest::{Client, Method, StatusCode};
use tracing::{debug, info, warn};

use crate::caldav::ical_parse;
use crate::caldav::xml;
use crate::models::{Calendar, Config, Event};

pub struct CalDavClient {
    client: Client,
    config: Config,
    base_url: String,
}

impl CalDavClient {
    /// Create a new CalDAV client from config
    pub fn new(config: Config) -> Result<Self, Box<dyn std::error::Error>> {
        let allow_invalid_certs = config.allow_invalid_certs;
        let client = Client::builder()
            .danger_accept_invalid_certs(allow_invalid_certs)
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let base_url = config.server_url.trim_end_matches('/').to_string();

        Ok(Self {
            client,
            config,
            base_url,
        })
    }

    /// Discover the calendar-home-set URL for the user
    pub async fn discover_home_set(&self) -> Result<String, Box<dyn std::error::Error>> {
        info!("Discovering calendar-home-set for {}", self.config.username);

        // First try the well-known URL
        let urls_to_try: Vec<String> = vec![
            format!("{}/.well-known/caldav", self.base_url),
            format!("{}/principals/{}/", self.base_url, self.config.username),
            format!(
                "{}/principals/users/{}/",
                self.base_url, self.config.username
            ),
            self.base_url.clone(),
        ];

        for url in &urls_to_try {
            debug!("Trying PROPFIND on {}", url);
            match self.propfind(url, &xml::propfind_calendar_home_set()).await {
                Ok(body) => {
                    if let Some(home_set) = xml::parse_home_set(&body) {
                        info!("Found calendar-home-set: {}", home_set);
                        let full_url = if home_set.starts_with("http") {
                            home_set
                        } else {
                            format!("{}{}", self.base_url.trim_end_matches('/'), home_set)
                        };
                        return Ok(full_url);
                    }
                }
                Err(e) => {
                    debug!("PROPFIND on {} failed: {}", url, e);
                }
            }
        }

        // Fallback: construct a likely URL for Nextcloud
        let fallback = format!("{}/calendars/{}/", self.base_url, self.config.username);
        warn!("Could not discover home-set, trying fallback: {}", fallback);
        Ok(fallback)
    }

    /// List all calendars from the home set
    pub async fn list_calendars(
        &self,
        home_set_url: &str,
    ) -> Result<Vec<Calendar>, Box<dyn std::error::Error>> {
        info!("Listing calendars from {}", home_set_url);

        let body = self
            .propfind(home_set_url, &xml::propfind_calendars())
            .await?;
        let responses = xml::parse_calendars(&body, &self.base_url);

        let mut calendars = Vec::new();
        for resp in responses {
            if !resp.is_calendar {
                continue;
            }
            // Filter by configured calendar names if specified
            if !self.config.calendars.is_empty()
                && !self.config.calendars.iter().any(|c| c == &resp.displayname)
            {
                continue;
            }

            // Generate a stable ID from the URL
            let id = url_to_id(&resp.href);

            calendars.push(Calendar {
                id,
                name: resp.displayname,
                url: resp.href,
                color: resp.calendar_color,
                ctag: resp.ctag,
                sync_token: None,
            });
        }

        info!("Found {} calendars", calendars.len());
        Ok(calendars)
    }

    /// Fetch events from a calendar in a given time range
    pub async fn fetch_events(
        &self,
        calendar_url: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<xml::EventResponse>, Box<dyn std::error::Error>> {
        let start_fmt = format_timestamp(start);
        let end_fmt = format_timestamp(end);

        debug!(
            "Fetching events from {} ({} to {})",
            calendar_url, start_fmt, end_fmt
        );

        let query = xml::calendar_query(&start_fmt, &end_fmt);
        let body = self.report(calendar_url, &query).await?;
        let responses = xml::parse_events(&body, &self.base_url);
        Ok(responses)
    }

    /// Fetch events from a calendar (network only, no DB writes)
    /// Returns raw event responses for the caller to persist
    pub async fn sync_calendar_fetch(
        &self,
        calendar_url: &str,
    ) -> Result<Vec<xml::EventResponse>, Box<dyn std::error::Error>> {
        let now = Local::now().timestamp();
        let start = now - (30 * 86400);
        let end = now + (90 * 86400);
        self.fetch_events(calendar_url, start, end).await
    }

    /// Sync events from a calendar and store in the database
    /// Uses upsert_event_preserving_sync to avoid overwriting local sync state
    #[allow(dead_code)]
    pub async fn sync_calendar(
        &self,
        calendar: &Calendar,
        conn: &rusqlite::Connection,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        let responses = self.sync_calendar_fetch(&calendar.url).await?;
        let mut count = 0;

        for resp in &responses {
            let events = ical_parse::parse_ical_events(&resp.ical_data, &calendar.id);
            for mut evt in events {
                evt.etag = Some(resp.etag.clone());
                evt.ical_data = resp.ical_data.clone();
                crate::db::upsert_event_preserving_sync(conn, &evt)?;
                count += 1;
            }
        }

        Ok(count)
    }

    /// Create a new event on the server
    pub async fn create_event(
        &self,
        calendar_url: &str,
        event: &Event,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let event_url = format!(
            "{}/{}.ics",
            calendar_url.trim_end_matches('/'),
            event.base_uid
        );

        let response = self
            .client
            .put(&event_url)
            .header("Content-Type", "text/calendar; charset=utf-8")
            .header("If-None-Match", "*")
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(event.ical_data.clone())
            .send()
            .await?;

        let status = response.status();
        if status == StatusCode::CREATED || status == StatusCode::NO_CONTENT {
            let etag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .trim_matches('"')
                .to_string();
            info!("Created event {} (etag: {})", event.uid, etag);
            Ok(etag)
        } else {
            let body = response.text().await.unwrap_or_default();
            Err(format!("Failed to create event: {} - {}", status, body).into())
        }
    }

    /// Delete an event from the server
    pub async fn delete_event(
        &self,
        calendar_url: &str,
        event_uid: &str,
        etag: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let event_url = format!("{}/{}.ics", calendar_url.trim_end_matches('/'), event_uid);

        let response = self
            .client
            .request(Method::DELETE, &event_url)
            .header("If-Match", format!("\"{}\"", etag))
            .basic_auth(&self.config.username, Some(&self.config.password))
            .send()
            .await?;

        let status = response.status();
        if status == StatusCode::NO_CONTENT || status == StatusCode::OK {
            info!("Deleted event {}", event_uid);
            Ok(())
        } else {
            let body = response.text().await.unwrap_or_default();
            Err(format!("Failed to delete event: {} - {}", status, body).into())
        }
    }

    /// Test connection to the CalDAV server
    #[allow(dead_code)]
    pub async fn test_connection(&self) -> Result<bool, Box<dyn std::error::Error>> {
        let url = format!("{}/.well-known/caldav", self.base_url);
        let response = self
            .client
            .request(Method::from_bytes(b"PROPFIND")?, &url)
            .header("Depth", "0")
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(xml::propfind_calendar_home_set())
            .send()
            .await?;

        Ok(response.status().is_success() || response.status() == StatusCode::MULTI_STATUS)
    }

    /// Fetch the sync token for a calendar (for incremental sync)
    pub async fn get_sync_token(
        &self,
        calendar_url: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error>> {
        let body = self
            .propfind(calendar_url, &xml::propfind_sync_token())
            .await?;
        Ok(xml::parse_sync_token(&body))
    }

    /// Perform an incremental sync using a sync-token (RFC 6578).
    /// Returns changed/added events, deleted hrefs, and the new sync-token.
    pub async fn sync_collection(
        &self,
        calendar_url: &str,
        sync_token: &str,
    ) -> Result<xml::SyncCollectionResult, Box<dyn std::error::Error>> {
        let query = xml::sync_collection(sync_token);
        let body = self.report(calendar_url, &query).await?;
        Ok(xml::parse_sync_collection(&body, &self.base_url))
    }

    // ── Internal HTTP methods ──

    async fn propfind(&self, url: &str, body: &str) -> Result<String, Box<dyn std::error::Error>> {
        let response = self
            .client
            .request(Method::from_bytes(b"PROPFIND")?, url)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(body.to_string())
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() && status != StatusCode::MULTI_STATUS {
            let text = response.text().await.unwrap_or_default();
            return Err(format!("PROPFIND failed: {} - {}", status, text).into());
        }

        Ok(response.text().await?)
    }

    async fn report(&self, url: &str, body: &str) -> Result<String, Box<dyn std::error::Error>> {
        let response = self
            .client
            .request(Method::from_bytes(b"REPORT")?, url)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(body.to_string())
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() && status != StatusCode::MULTI_STATUS {
            let text = response.text().await.unwrap_or_default();
            return Err(format!("REPORT failed: {} - {}", status, text).into());
        }

        Ok(response.text().await?)
    }
}

// ── Helpers ──

fn url_to_id(url: &str) -> String {
    // Generate a stable ID from the URL path
    let path = url.trim_end_matches('/');
    if let Some(slash) = path.rfind('/') {
        path[slash + 1..].to_string()
    } else {
        // Fallback: hash the URL
        format!("{:x}", md5_hash(path))
    }
}

fn md5_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

/// Format a UNIX timestamp as iCal UTC datetime (YYYYMMDDTHHMMSSZ)
fn format_timestamp(ts: i64) -> String {
    let dt = chrono::Utc
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(chrono::Utc::now);
    dt.format("%Y%m%dT%H%M%SZ").to_string()
}
