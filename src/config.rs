use std::fs;
use std::path::PathBuf;

use crate::models::Config;

/// Get the config directory path (~/.config/cald)
pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cald")
}

/// Get the config file path
pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Get the data directory path (~/.local/share/cald)
pub fn data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cald")
}

/// Get the SQLite database path
pub fn db_path() -> PathBuf {
    data_dir().join("cache.db")
}

/// Load config from disk, or return default if not found
/// Supports CALD_PASSWORD env var as a fallback for the password field
pub fn load_config() -> Result<Config, Box<dyn std::error::Error>> {
    let path = config_path();
    if !path.exists() {
        return Err(format!(
            "Config file not found: {}. Run `cald setup` first.",
            path.display()
        )
        .into());
    }
    let content = fs::read_to_string(&path)?;
    let mut config: Config = toml::from_str(&content)?;
    // Allow CALD_PASSWORD env var to override the config file password.
    // Env var takes precedence if set, allowing CI/CD and keyring integration.
    if let Ok(env_pw) = std::env::var("CALD_PASSWORD") {
        config.password = env_pw;
    }
    Ok(config)
}

/// Save config to disk, creating directories as needed
#[allow(dead_code)]
pub fn save_config(config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    let content = toml::to_string_pretty(config)?;
    fs::write(config_path(), content)?;
    Ok(())
}

/// Generate a template config file string
pub fn generate_template() -> Result<String, Box<dyn std::error::Error>> {
    let config = Config {
        server_url: "https://cloud.example.com/remote.php/dav".to_string(),
        username: "you@example.com".to_string(),
        password: String::new(), // Use CALD_PASSWORD env var for better security
        sync_interval: 300,
        notify_minutes: 10,
        notifications: true,
        calendars: vec![],
        allow_invalid_certs: false,
        rrule_limit: 100,
    };
    let toml_str = toml::to_string_pretty(&config)?;
    Ok(format!(
        "# CalD Configuration\n# See https://github.com/cald/cald for docs\n\n{}",
        toml_str
    ))
}

/// Create default config file (for `cald setup`)
pub fn create_default_config() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    let path = config_path();
    if path.exists() {
        return Ok(path);
    }
    let template = generate_template()?;
    fs::write(&path, template)?;
    Ok(path)
}

/// Well-known CalDAV URL patterns for auto-detection
#[allow(dead_code)]
pub fn detect_caldav_url(server: &str) -> Option<String> {
    // Common CalDAV endpoints
    let patterns = [
        // Nextcloud
        format!("{}/remote.php/dav", server.trim_end_matches('/')),
        // Baïkal
        format!("{}/dav.php", server.trim_end_matches('/')),
        // Radicale
        format!("{}/", server.trim_end_matches('/')),
        // iCloud (special)
        "https://caldav.icloud.com".to_string(),
        // Fastmail
        "https://caldav.fastmail.com/dav".to_string(),
        // Generic .well-known
        format!("{}/.well-known/caldav", server.trim_end_matches('/')),
    ];

    // If the user gave a full URL already, just use it
    if server.contains("/dav") || server.contains("/calendars") {
        return Some(server.to_string());
    }

    // Try to guess based on the domain
    let host = server
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    if host.contains("icloud.com") {
        return Some("https://caldav.icloud.com".to_string());
    }
    if host.contains("fastmail.com") {
        return Some("https://caldav.fastmail.com/dav".to_string());
    }

    // Default: append /remote.php/dav for Nextcloud-like servers
    Some(patterns[0].clone())
}
