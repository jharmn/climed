//! JSON payloads published to MQTT. Every payload carries `device` and `ts` (Unix seconds).

use std::{
    net::Ipv4Addr,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::{alerts::Alert, sensor::Reading};

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn round(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round() / f
}

/// `humidity_pct` is left out entirely when the sensor has no humidity sensor (BMP280).
pub fn reading(r: &Reading) -> Value {
    let mut v = json!({
        "temperature_c": round(r.temperature_c, 2),
        "pressure_hpa": round(r.pressure_hpa, 1),
    });
    if let Some(h) = r.humidity_pct {
        v["humidity_pct"] = json!(round(h, 1));
    }
    v
}

pub fn telemetry(device: &str, r: &Reading) -> String {
    let mut v = reading(r);
    v["device"] = json!(device);
    v["ts"] = json!(unix_time());
    v.to_string()
}

pub fn status(device: &str, state: &str, tailnet_ip: Option<Ipv4Addr>) -> String {
    json!({
        "device": device,
        "ts": unix_time(),
        "state": state,
        "version": env!("CARGO_PKG_VERSION"),
        "tailnet_ip": tailnet_ip.map(|ip| ip.to_string()),
    })
    .to_string()
}

pub fn alert(device: &str, a: &Alert) -> String {
    let mut v = serde_json::to_value(a).unwrap_or_else(|_| json!({}));
    v["device"] = json!(device);
    v["ts"] = json!(unix_time());
    v.to_string()
}

pub fn logs(device: &str, lines: &[String]) -> String {
    json!({ "device": device, "ts": unix_time(), "lines": lines }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_includes_humidity_only_when_measured() {
        let mut r = Reading {
            temperature_c: 21.456,
            humidity_pct: Some(48.33),
            pressure_hpa: 1012.64,
        };
        let v = reading(&r);
        assert_eq!(v["temperature_c"], 21.46);
        assert_eq!(v["humidity_pct"], 48.3);
        assert_eq!(v["pressure_hpa"], 1012.6);

        r.humidity_pct = None;
        let v = reading(&r);
        assert!(v.get("humidity_pct").is_none());
        assert_eq!(v["temperature_c"], 21.46);
    }
}
