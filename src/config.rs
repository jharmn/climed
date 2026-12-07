//! Configuration, read from a TOML file (by default `app_config.toml` on the boot partition).

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

/// Locations searched for the config file when none is given, in order. Raspberry Pi OS
/// Bookworm and later mount the FAT boot partition at `/boot/firmware`; older images and many
/// other boards use `/boot`.
pub const DEFAULT_CONFIG_PATHS: &[&str] = &["/boot/app_config.toml", "/boot/firmware/app_config.toml"];

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("no config file found (searched: {0}); pass --config")]
    NotFound(String),
    #[error("reading {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("parsing {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub device: DeviceConfig,
    /// Present: join the tailnet in-process with tailscale-rs. Absent: use the OS network
    /// (e.g. on a host that already runs `tailscaled`, or a trusted LAN).
    pub tailscale: Option<TailscaleConfig>,
    pub mqtt: MqttConfig,
    #[serde(default)]
    pub sensor: SensorConfig,
    pub thresholds: Thresholds,
    #[serde(default)]
    pub alerts: AlertsConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    /// Identifies this device: the default MQTT topic prefix (`climed/<name>`), tailnet hostname
    /// and MQTT client id, and the `device` field in every payload. Lowercase letters, digits and
    /// `-`.
    pub name: String,
    /// Seconds between sensor readings.
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
}

fn default_interval() -> u64 {
    60
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailscaleConfig {
    /// Tailscale auth key (`tskey-auth-...`). Only used to register the node the first time, or
    /// if the stored identity is no longer authorized.
    #[serde(alias = "identity_key")]
    pub auth_key: Option<String>,

    /// Where the node's private keys are persisted. Must be on writable storage that survives
    /// reboots, or the device registers as a new node every boot. Defaults to
    /// `tailscale_state.json` next to the config file.
    #[serde(default)]
    pub state_file: PathBuf,

    /// Hostname requested on the tailnet. Defaults to `device.name`.
    #[serde(default)]
    pub hostname: String,

    /// ACL tags to request, e.g. `["tag:sensor"]`. Must be permitted by the auth key.
    #[serde(default)]
    pub tags: Vec<String>,

    /// Register as an ephemeral node.
    #[serde(default)]
    pub ephemeral: bool,

    /// Alternate control server (e.g. headscale). Defaults to Tailscale's.
    pub control_url: Option<String>,
}

// Hand-written so the auth key never ends up in logs.
impl std::fmt::Debug for TailscaleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TailscaleConfig")
            .field("auth_key", &self.auth_key.as_ref().map(|_| "<redacted>"))
            .field("state_file", &self.state_file)
            .field("hostname", &self.hostname)
            .field("tags", &self.tags)
            .field("ephemeral", &self.ephemeral)
            .field("control_url", &self.control_url)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MqttConfig {
    /// Broker host. With `[tailscale]` this must be a tailnet IP (tailscale-rs has no MagicDNS
    /// yet); without it, any hostname or IP the OS can resolve.
    pub broker_address: String,
    #[serde(default = "default_mqtt_port")]
    pub port: u16,
    /// Topics are `<prefix>/telemetry`, `<prefix>/status`, `<prefix>/status/log` and
    /// `<prefix>/alert/<condition>/<raised|cleared>`. Defaults to `climed/<device.name>`, so a
    /// broker ACL of `climed/#` covers every device.
    #[serde(default)]
    pub topic_prefix: String,
    /// Defaults to `device.name`.
    #[serde(default)]
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl std::fmt::Debug for MqttConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttConfig")
            .field("broker_address", &self.broker_address)
            .field("port", &self.port)
            .field("topic_prefix", &self.topic_prefix)
            .field("client_id", &self.client_id)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl MqttConfig {
    pub fn topic(&self, suffix: &str) -> String {
        format!("{}/{suffix}", self.topic_prefix)
    }
}

fn default_mqtt_port() -> u16 {
    1883
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SensorConfig {
    /// I2C bus number (`/dev/i2c-N`). On a Raspberry Pi, bus 1 is the GPIO header (pins 3/5).
    pub i2c_bus: u8,
    /// BME280/BMP280 address: 0x76 (SDO to GND) or 0x77 (SDO to VCC).
    pub i2c_address: u8,
    /// Use a simulated sensor instead of real hardware (development / bench testing).
    pub mock: bool,
}

impl Default for SensorConfig {
    fn default() -> Self {
        Self {
            i2c_bus: 1,
            i2c_address: 0x76,
            mock: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    pub temp_max_c: f64,
    pub temp_min_c: f64,
    pub humidity_min_pct: f64,
    pub humidity_max_pct: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AlertsConfig {
    /// Minimum seconds between repeat alerts for a condition that stays out of range.
    pub repeat_after_secs: u64,
    /// Consecutive failed sensor reads before a `sensor_offline` alert.
    pub sensor_failure_alert_after: u32,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            repeat_after_secs: 3600,
            sensor_failure_alert_after: 3,
        }
    }
}

impl AlertsConfig {
    pub fn repeat_after(&self) -> Duration {
        Duration::from_secs(self.repeat_after_secs)
    }
}

impl Config {
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.device.interval_secs)
    }

    /// Load from `path` if given, otherwise the first of [`DEFAULT_CONFIG_PATHS`] that exists.
    pub fn load(path: Option<&Path>) -> Result<(Self, PathBuf), ConfigError> {
        let path = match path {
            Some(p) => p.to_owned(),
            None => DEFAULT_CONFIG_PATHS
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
                .ok_or_else(|| ConfigError::NotFound(DEFAULT_CONFIG_PATHS.join(", ")))?,
        };
        let config = Self::from_file(&path)?;
        Ok((config, path))
    }

    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        let mut config = Self::parse(&text).map_err(|e| match e {
            ParseError::Toml(source) => ConfigError::Parse {
                path: path.to_owned(),
                source,
            },
            ParseError::Invalid(msg) => ConfigError::Invalid(msg),
        })?;
        if let Some(ts) = &mut config.tailscale
            && ts.state_file.as_os_str().is_empty()
        {
            let dir = path.parent().unwrap_or(Path::new("."));
            ts.state_file = dir.join("tailscale_state.json");
        }
        Ok(config)
    }

    fn parse(text: &str) -> Result<Self, ParseError> {
        let mut config: Config = toml::from_str(text).map_err(ParseError::Toml)?;
        config.fill_defaults();
        config.validate().map_err(ParseError::Invalid)?;
        Ok(config)
    }

    /// Derive unset names from `device.name`.
    fn fill_defaults(&mut self) {
        let name = &self.device.name;
        if self.mqtt.topic_prefix.is_empty() {
            self.mqtt.topic_prefix = format!("climed/{name}");
        }
        if self.mqtt.client_id.is_empty() {
            self.mqtt.client_id = name.clone();
        }
        if let Some(ts) = &mut self.tailscale
            && ts.hostname.is_empty()
        {
            ts.hostname = name.clone();
        }
    }

    fn validate(&self) -> Result<(), String> {
        let name = &self.device.name;
        let name_ok = !name.is_empty()
            && name.len() <= 63
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-');
        if !name_ok {
            return Err(format!(
                "device.name {name:?} must be 1-63 lowercase letters, digits or '-' (not at either end)"
            ));
        }
        if self.device.interval_secs == 0 {
            return Err("device.interval_secs must be > 0".into());
        }

        let t = &self.thresholds;
        if t.temp_min_c >= t.temp_max_c {
            return Err("thresholds.temp_min_c must be below temp_max_c".into());
        }
        if let Some(max) = t.humidity_max_pct
            && max <= t.humidity_min_pct
        {
            return Err("thresholds.humidity_max_pct must be above humidity_min_pct".into());
        }

        let m = &self.mqtt;
        let prefix = &m.topic_prefix;
        if prefix.contains(['+', '#']) || prefix.starts_with('/') || prefix.ends_with('/') {
            return Err(format!(
                "mqtt.topic_prefix {prefix:?} must not contain '+' or '#' or start/end with '/'"
            ));
        }
        if m.broker_address.is_empty() {
            return Err("mqtt.broker_address must be set".into());
        }
        if m.password.is_some() && m.username.is_none() {
            return Err("mqtt.password requires mqtt.username".into());
        }

        if self.tailscale.is_some() {
            if !cfg!(feature = "tailscale") {
                return Err("[tailscale] is configured but this build has no tailscale support (built without the `tailscale` feature)".into());
            }
            if m.broker_address.parse::<IpAddr>().is_err() {
                return Err(format!(
                    "mqtt.broker_address {:?} must be a tailnet IP when using [tailscale] (no MagicDNS support yet)",
                    m.broker_address
                ));
            }
        }
        Ok(())
    }
}

enum ParseError {
    Toml(toml::de::Error),
    Invalid(String),
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    const TAILSCALE: &str = "[tailscale]\nidentity_key = \"tskey-auth-xyz\"\n";

    /// Base config; includes `[tailscale]` only when the feature is compiled in.
    const MINIMAL_TEMPLATE: &str = r#"
[device]
name = "greenhouse"

TAILSCALE_SECTION
[mqtt]
broker_address = "100.64.0.5"

[thresholds]
temp_max_c = 30.0
temp_min_c = 15.0
humidity_min_pct = 40.0
"#;

    fn minimal() -> String {
        let ts = if cfg!(feature = "tailscale") { TAILSCALE } else { "" };
        MINIMAL_TEMPLATE.replace("TAILSCALE_SECTION\n", ts)
    }

    fn parse(text: &str) -> Result<Config, String> {
        Config::parse(text).map_err(|e| match e {
            ParseError::Toml(e) => e.to_string(),
            ParseError::Invalid(e) => e,
        })
    }

    #[test]
    fn names_derive_from_device_name() {
        let c = parse(&minimal()).unwrap();
        assert_eq!(c.mqtt.topic("telemetry"), "climed/greenhouse/telemetry");
        assert_eq!(c.mqtt.client_id, "greenhouse");
        #[cfg(feature = "tailscale")]
        {
            let ts = c.tailscale.as_ref().unwrap();
            assert_eq!(ts.hostname, "greenhouse");
            assert_eq!(ts.auth_key.as_deref(), Some("tskey-auth-xyz"));
        }
        assert_eq!(c.mqtt.port, 1883);
        assert_eq!(c.device.interval_secs, 60);
        assert_eq!(c.sensor.i2c_address, 0x76);
        assert_eq!(c.alerts.repeat_after_secs, 3600);
    }

    #[test]
    fn explicit_names_win() {
        let text = minimal().replace(
            "broker_address = \"100.64.0.5\"",
            "broker_address = \"100.64.0.5\"\ntopic_prefix = \"site/shed\"\nclient_id = \"shed-1\"",
        );
        let c = parse(&text).unwrap();
        assert_eq!(c.mqtt.topic("status"), "site/shed/status");
        assert_eq!(c.mqtt.client_id, "shed-1");
    }

    #[cfg(feature = "tailscale")]
    #[test]
    fn state_file_defaults_next_to_config() {
        let dir = std::env::temp_dir().join(format!("gh-cfg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app_config.toml");
        std::fs::write(&path, minimal()).unwrap();
        let c = Config::from_file(&path).ok().unwrap();
        assert_eq!(c.tailscale.unwrap().state_file, dir.join("tailscale_state.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn example_config_is_valid() {
        let text = include_str!("../deploy/app_config.example.toml");
        if cfg!(feature = "tailscale") {
            let c = parse(text).unwrap();
            assert!(c.tailscale.is_some());
            assert!(!c.sensor.mock);
        } else {
            let err = parse(text).err().unwrap();
            assert!(err.contains("tailscale"), "{err}");
        }
    }

    #[test]
    fn without_tailscale_section_broker_may_be_a_hostname() {
        let text = minimal().replace(TAILSCALE, "").replace("100.64.0.5", "mqtt.lan");
        let c = parse(&text).unwrap();
        assert!(c.tailscale.is_none());
    }

    #[cfg(feature = "tailscale")]
    #[test]
    fn tailscale_requires_ip_broker() {
        let err = parse(&minimal().replace("100.64.0.5", "mqtt.lan")).err().unwrap();
        assert!(err.contains("tailnet IP"), "{err}");
    }

    #[test]
    fn rejects_bad_device_names() {
        for bad in ["", "Green", "green house", "-x", "x-", "a/b"] {
            let text = minimal().replace("name = \"greenhouse\"", &format!("name = {bad:?}"));
            assert!(parse(&text).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn rejects_wildcard_prefix() {
        let text = minimal().replace(
            "broker_address = \"100.64.0.5\"",
            "broker_address = \"100.64.0.5\"\ntopic_prefix = \"a/+/b\"",
        );
        assert!(parse(&text).is_err());
    }

    #[test]
    fn rejects_inverted_thresholds() {
        assert!(parse(&minimal().replace("temp_min_c = 15.0", "temp_min_c = 35.0")).is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(parse(&format!("{}\n[alerts]\ntelegram_bot_token = \"x\"\n", minimal())).is_err());
    }

    #[test]
    fn debug_redacts_secrets() {
        let text = minimal().replace(
            "[thresholds]",
            "username = \"u\"\npassword = \"hunter2\"\n\n[thresholds]",
        );
        let dbg = format!("{:?}", parse(&text).unwrap());
        assert!(!dbg.contains("tskey-auth-xyz"));
        assert!(!dbg.contains("hunter2"));
    }
}
