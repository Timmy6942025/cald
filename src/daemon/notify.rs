//! Desktop notification support via notify-rust

use notify_rust::Notification;

/// Send a desktop notification for an upcoming event
pub fn send_notification(summary: &str, body: &str) -> Result<(), Box<dyn std::error::Error>> {
    Notification::new()
        .summary(summary)
        .body(body)
        .icon("calendar")
        .timeout(notify_rust::Timeout::Milliseconds(8000))
        .show()?;
    Ok(())
}
