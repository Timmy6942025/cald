//! CalDAV XML request templates and response parsing

use quick_xml::events::Event;
use quick_xml::Reader;

// ── XML Namespace constants ──
pub const DAV_NS: &str = "DAV:";
pub const CALDAV_NS: &str = "urn:ietf:params:xml:ns:caldav";
pub const APPLE_CALENDAR_NS: &str = "http://apple.com/ns/ical/1.0";

// ── Request bodies ──

/// PROPFIND to discover the calendar-home-set
pub fn propfind_calendar_home_set() -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="{dav}" xmlns:c="{cal}">
  <d:prop>
    <c:calendar-home-set/>
  </d:prop>
</d:propfind>"#,
        dav = DAV_NS,
        cal = CALDAV_NS
    )
}

/// PROPFIND to list calendars in the home set
pub fn propfind_calendars() -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="{dav}" xmlns:c="{cal}" xmlns:a="{apple}">
  <d:prop>
    <d:displayname/>
    <d:resourcetype/>
    <c:calendar-color/>
    <d:getctag/>
  </d:prop>
</d:propfind>"#,
        dav = DAV_NS,
        cal = CALDAV_NS,
        apple = APPLE_CALENDAR_NS
    )
}

/// REPORT calendar-query to fetch events in a time range
pub fn calendar_query(start: &str, end: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="{dav}" xmlns:c="{cal}">
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VEVENT">
        <c:time-range start="{start}" end="{end}"/>
      </c:comp-filter>
    </c:comp-filter>
  </c:filter>
</c:calendar-query>"#,
        dav = DAV_NS,
        cal = CALDAV_NS,
        start = start,
        end = end
    )
}

/// PROPFIND for sync-token based incremental sync
pub fn propfind_sync_token() -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="{dav}" xmlns:c="{cal}">
  <d:prop>
    <d:getctag/>
    <d:sync-token/>
  </d:prop>
</d:propfind>"#,
        dav = DAV_NS,
        cal = CALDAV_NS
    )
}

/// REPORT sync-collection for incremental changes
pub fn sync_collection(sync_token: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="{dav}" xmlns:c="{cal}">
  <d:sync-token>{token}</d:sync-token>
  <d:sync-level>1</d:sync-level>
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
</d:sync-collection>"#,
        dav = DAV_NS,
        cal = CALDAV_NS,
        token = sync_token
    )
}

// ── Response parsing ──

/// Parse the calendar-home-set from PROPFIND response
pub fn parse_home_set(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut in_home_set = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref());
                if name == "calendar-home-set" {
                    in_home_set = true;
                }
            }
            Ok(Event::Empty(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref());
                if name == "calendar-home-set" {
                    in_home_set = true;
                }
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref());
                if name == "calendar-home-set" {
                    in_home_set = false;
                }
            }
            Ok(Event::Text(e)) if in_home_set => {
                if let Ok(text) = e.unescape() {
                    let href = text.trim().to_string();
                    if !href.is_empty() {
                        return Some(href);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

/// Parsed calendar from PROPFIND response
#[derive(Debug, Clone)]
pub struct CalendarResponse {
    pub href: String,
    pub displayname: String,
    pub calendar_color: Option<String>,
    pub ctag: Option<String>,
    pub is_calendar: bool,
}

/// Parse calendars from PROPFIND response on the home set
pub fn parse_calendars(xml: &str, base_url: &str) -> Vec<CalendarResponse> {
    let mut results = Vec::new();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut current_href = String::new();
    let mut current_name = String::new();
    let mut current_color: Option<String> = None;
    let mut current_ctag: Option<String> = None;
    let mut is_calendar = false;
    let mut in_response = false;
    let mut in_propstat = false;
    let mut current_tag = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                match name.as_str() {
                    "response" => {
                        in_response = true;
                        current_href.clear();
                        current_name.clear();
                        current_color = None;
                        current_ctag = None;
                        is_calendar = false;
                    }
                    "propstat" => in_propstat = true,
                    "resourcetype" => {} // will check for calendar inside
                    _ => {}
                }
                current_tag = name;
            }
            Ok(Event::Empty(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                if name == "calendar" && in_response {
                    is_calendar = true;
                }
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                match name.as_str() {
                    "response" => {
                        in_response = false;
                        if is_calendar && !current_href.is_empty() {
                            let href = if current_href.starts_with("http") {
                                current_href.clone()
                            } else {
                                format!("{}{}", base_url.trim_end_matches('/'), current_href)
                            };
                            results.push(CalendarResponse {
                                href,
                                displayname: current_name.clone(),
                                calendar_color: current_color.clone(),
                                ctag: current_ctag.clone(),
                                is_calendar,
                            });
                        }
                    }
                    "propstat" => in_propstat = false,
                    _ => {}
                }
                current_tag.clear();
            }
            Ok(Event::Text(e)) if in_response => {
                if let Ok(text) = e.unescape() {
                    let val = text.trim().to_string();
                    if !val.is_empty() {
                        // href is a direct child of <response>, NOT inside <propstat>
                        if current_tag == "href" {
                            current_href = val;
                        } else if in_propstat {
                            match current_tag.as_str() {
                                "displayname" => current_name = val,
                                "calendar-color" => current_color = Some(val),
                                "getctag" => current_ctag = Some(val),
                                _ => {}
                            }
                        }
                        // Clear current_tag after consuming text to prevent
                        // whitespace nodes from re-matching the previous tag
                        current_tag.clear();
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    results
}

/// Parsed event from REPORT calendar-query response
#[derive(Debug, Clone)]
pub struct EventResponse {
    /// Event URL on the server (used for DELETE/PUT operations)
    #[allow(dead_code)]
    pub href: String,
    pub etag: String,
    pub ical_data: String,
}

/// Parse events from REPORT calendar-query response
pub fn parse_events(xml: &str, base_url: &str) -> Vec<EventResponse> {
    let mut results = Vec::new();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut current_href = String::new();
    let mut current_etag = String::new();
    let mut current_ical = String::new();
    let mut in_response = false;
    let mut in_propstat = false;
    let mut in_calendardata = false;
    let mut current_tag = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                match name.as_str() {
                    "response" => {
                        in_response = true;
                        current_href.clear();
                        current_etag.clear();
                        current_ical.clear();
                    }
                    "propstat" => in_propstat = true,
                    "calendar-data" => in_calendardata = true,
                    _ => {}
                }
                current_tag = name;
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                match name.as_str() {
                    "response" => {
                        in_response = false;
                        if !current_href.is_empty() {
                            let href = if current_href.starts_with("http") {
                                current_href.clone()
                            } else {
                                format!("{}{}", base_url.trim_end_matches('/'), current_href)
                            };
                            results.push(EventResponse {
                                href,
                                etag: current_etag.clone(),
                                ical_data: current_ical.clone(),
                            });
                        }
                    }
                    "propstat" => in_propstat = false,
                    "calendar-data" => {
                        in_calendardata = false;
                    }
                    _ => {}
                }
                current_tag.clear();
            }
            Ok(Event::Text(e)) if in_response => {
                if let Ok(text) = e.unescape() {
                    if in_calendardata {
                        current_ical.push_str(&text);
                    } else {
                        let val = text.trim().to_string();
                        if !val.is_empty() {
                            // href is a direct child of <response>, NOT inside <propstat>
                            if current_tag == "href" {
                                current_href = val;
                            } else if in_propstat && current_tag == "getetag" {
                                current_etag = val.trim_matches('"').to_string();
                            }
                            // Clear current_tag after consuming text to prevent
                            // whitespace nodes from re-matching the previous tag
                            current_tag.clear();
                        }
                    }
                }
            }
            Ok(Event::CData(e)) if in_calendardata => {
                current_ical.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    results
}

/// Parse sync-token from a response
pub fn parse_sync_token(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut in_token = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref());
                if name == "sync-token" {
                    in_token = true;
                }
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref());
                if name == "sync-token" {
                    in_token = false;
                }
            }
            Ok(Event::Text(e)) if in_token => {
                if let Ok(text) = e.unescape().map(|t| t.trim().to_string()) {
                    return Some(text);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

/// Parsed result from a sync-collection REPORT response (RFC 6578).
/// Contains changed/added events, deleted hrefs, and the new sync-token.
#[derive(Debug, Clone)]
pub struct SyncCollectionResult {
    /// New sync-token for the next incremental sync
    pub sync_token: Option<String>,
    /// Changed or added events (have calendar-data)
    pub changed: Vec<EventResponse>,
    /// Hrefs of deleted events (no calendar-data, typically 404 status)
    pub deleted_hrefs: Vec<String>,
}

/// Parse a sync-collection REPORT response (RFC 6578).
///
/// This differs from `parse_events` because sync-collection responses include:
/// - Changed/added items with `<propstat>` containing `<getetag>` and `<c:calendar-data>`
/// - Deleted items with `<status>404 Not Found</status>` and no propstat/calendar-data
/// - A top-level `<sync-token>` element (outside any `<response>`)
pub fn parse_sync_collection(xml: &str, base_url: &str) -> SyncCollectionResult {
    let mut sync_token: Option<String> = None;
    let mut changed: Vec<EventResponse> = Vec::new();
    let mut deleted_hrefs: Vec<String> = Vec::new();

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    // Per-response state
    let mut current_href = String::new();
    let mut current_etag = String::new();
    let mut current_ical = String::new();
    let mut in_response = false;
    let mut in_propstat = false;
    let mut in_calendardata = false;
    let mut has_calendar_data = false;
    let mut current_tag = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                match name.as_str() {
                    "response" => {
                        in_response = true;
                        current_href.clear();
                        current_etag.clear();
                        current_ical.clear();
                        has_calendar_data = false;
                    }
                    "propstat" => in_propstat = true,
                    "calendar-data" => {
                        in_calendardata = true;
                        has_calendar_data = true;
                    }
                    // sync-token: text is captured in the Text event branch
                    // via the `current_tag == "sync-token"` check below
                    _ => {}
                }
                current_tag = name;
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let name = String::from_utf8_lossy(local.as_ref()).to_string();
                match name.as_str() {
                    "response" => {
                        in_response = false;
                        if !current_href.is_empty() {
                            let href = if current_href.starts_with("http") {
                                current_href.clone()
                            } else {
                                format!("{}{}", base_url.trim_end_matches('/'), current_href)
                            };

                            if has_calendar_data {
                                // Changed/added event
                                changed.push(EventResponse {
                                    href,
                                    etag: current_etag.clone(),
                                    ical_data: current_ical.clone(),
                                });
                            } else {
                                // Deleted event (no calendar-data, typically 404 status)
                                deleted_hrefs.push(href);
                            }
                        }
                    }
                    "propstat" => in_propstat = false,
                    "calendar-data" => in_calendardata = false,
                    _ => {}
                }
                current_tag.clear();
            }
            Ok(Event::Text(e)) => {
                if let Ok(text) = e.unescape() {
                    if in_calendardata {
                        current_ical.push_str(&text);
                    } else if in_response {
                        let val = text.trim().to_string();
                        if !val.is_empty() {
                            if current_tag == "href" {
                                current_href = val;
                            } else if in_propstat && current_tag == "getetag" {
                                current_etag = val.trim_matches('"').to_string();
                            }
                            current_tag.clear();
                        }
                    } else if current_tag == "sync-token" {
                        // Top-level sync-token
                        let token = text.trim().to_string();
                        if !token.is_empty() {
                            sync_token = Some(token);
                        }
                    }
                }
            }
            Ok(Event::CData(e)) if in_calendardata => {
                current_ical.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    SyncCollectionResult {
        sync_token,
        changed,
        deleted_hrefs,
    }
}
