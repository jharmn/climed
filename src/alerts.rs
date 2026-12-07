//! Threshold evaluation with hysteresis and repeat suppression, so a value hovering at a limit
//! produces one alert (plus a reminder every `repeat_after`) rather than one per reading.
//!
//! Alerts are structured data; turning them into human-readable notifications is the job of
//! whatever consumes the MQTT topic (e.g. mqttwarn).

use std::{collections::BTreeMap, time::Duration};

use serde::Serialize;
use tokio::time::Instant;

use crate::{config::Thresholds, sensor::Reading};

/// How far back inside the limit a value must return before the condition clears.
const TEMP_HYSTERESIS_C: f64 = 0.5;
const HUMIDITY_HYSTERESIS_PCT: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    TempHigh,
    TempLow,
    HumidityLow,
    HumidityHigh,
    SensorOffline,
}

impl Condition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TempHigh => "temp_high",
            Self::TempLow => "temp_low",
            Self::HumidityLow => "humidity_low",
            Self::HumidityHigh => "humidity_high",
            Self::SensorOffline => "sensor_offline",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertState {
    Raised,
    Cleared,
}

impl AlertState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raised => "raised",
            Self::Cleared => "cleared",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alert {
    pub condition: Condition,
    pub state: AlertState,
    /// A repeat of an alert already delivered, sent because the condition persists.
    pub reminder: bool,
    /// The reading that triggered the change (temperature or humidity).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The configured threshold that was crossed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    /// `sensor_offline` only: consecutive failed reads and the last error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failures: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Alert {
    fn new(condition: Condition, (state, reminder): (AlertState, bool)) -> Self {
        Self {
            condition,
            state,
            reminder,
            value: None,
            limit: None,
            failures: None,
            error: None,
        }
    }

    fn with_value(mut self, value: f64, limit: f64) -> Self {
        self.value = Some((value * 10.0).round() / 10.0);
        self.limit = Some(limit);
        self
    }
}

#[derive(Default)]
pub struct AlertTracker {
    /// Active conditions, with when we last successfully notified about each.
    active: BTreeMap<Condition, Option<Instant>>,
}

impl AlertTracker {
    pub fn evaluate_reading(
        &mut self,
        r: &Reading,
        t: &Thresholds,
        now: Instant,
        repeat_after: Duration,
    ) -> Vec<Alert> {
        let mut out = Vec::new();
        // A good reading means the sensor is back.
        if let Some(change) = self.step(Condition::SensorOffline, false, true, now, repeat_after) {
            out.push(Alert::new(Condition::SensorOffline, change));
        }

        let temp = r.temperature_c;
        let hum = r.humidity_pct;
        let mut check = |c, breached, recovered, value, limit| {
            if let Some(change) = self.step(c, breached, recovered, now, repeat_after) {
                out.push(Alert::new(c, change).with_value(value, limit));
            }
        };
        check(
            Condition::TempHigh,
            temp > t.temp_max_c,
            temp <= t.temp_max_c - TEMP_HYSTERESIS_C,
            temp,
            t.temp_max_c,
        );
        check(
            Condition::TempLow,
            temp < t.temp_min_c,
            temp >= t.temp_min_c + TEMP_HYSTERESIS_C,
            temp,
            t.temp_min_c,
        );
        // No humidity sensor (BMP280): humidity conditions are neither raised nor cleared.
        let Some(hum) = hum else { return out };
        check(
            Condition::HumidityLow,
            hum < t.humidity_min_pct,
            hum >= t.humidity_min_pct + HUMIDITY_HYSTERESIS_PCT,
            hum,
            t.humidity_min_pct,
        );
        if let Some(max) = t.humidity_max_pct {
            check(
                Condition::HumidityHigh,
                hum > max,
                hum <= max - HUMIDITY_HYSTERESIS_PCT,
                hum,
                max,
            );
        }
        out
    }

    pub fn evaluate_sensor_failure(
        &mut self,
        consecutive_failures: u32,
        alert_after: u32,
        error: &str,
        now: Instant,
        repeat_after: Duration,
    ) -> Vec<Alert> {
        let breached = consecutive_failures >= alert_after.max(1);
        self.step(Condition::SensorOffline, breached, false, now, repeat_after)
            .map(|change| Alert {
                failures: Some(consecutive_failures),
                error: Some(error.to_owned()),
                ..Alert::new(Condition::SensorOffline, change)
            })
            .into_iter()
            .collect()
    }

    /// Record that a raised alert was delivered.
    pub fn mark_sent(&mut self, condition: Condition, now: Instant) {
        if let Some(last) = self.active.get_mut(&condition) {
            *last = Some(now);
        }
    }

    /// Advance one condition; returns the state change to announce, if any.
    fn step(
        &mut self,
        c: Condition,
        breached: bool,
        recovered: bool,
        now: Instant,
        repeat_after: Duration,
    ) -> Option<(AlertState, bool)> {
        match self.active.get(&c).copied() {
            None if breached => {
                self.active.insert(c, None);
                Some((AlertState::Raised, false))
            }
            None => None,
            Some(last) if recovered => {
                self.active.remove(&c);
                // Only announce recovery if the problem was actually announced.
                last.map(|_| (AlertState::Cleared, false))
            }
            Some(None) => Some((AlertState::Raised, false)), // never delivered: retry
            Some(Some(at)) if now.duration_since(at) >= repeat_after => Some((AlertState::Raised, true)),
            Some(Some(_)) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPEAT: Duration = Duration::from_secs(3600);

    fn thresholds() -> Thresholds {
        Thresholds {
            temp_max_c: 30.0,
            temp_min_c: 15.0,
            humidity_min_pct: 40.0,
            humidity_max_pct: None,
        }
    }

    fn reading(t: f64, h: f64) -> Reading {
        Reading {
            temperature_c: t,
            humidity_pct: Some(h),
            pressure_hpa: 1013.0,
        }
    }

    #[test]
    fn no_humidity_sensor_still_checks_temperature_only() {
        let mut s = AlertTracker::default();
        let t0 = Instant::now();
        // Far below humidity_min_pct would alert if humidity were measured; temp is too high.
        let r = Reading {
            temperature_c: 31.0,
            humidity_pct: None,
            pressure_hpa: 1013.0,
        };
        let a = s.evaluate_reading(&r, &thresholds(), t0, REPEAT);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].condition, Condition::TempHigh);
    }

    #[test]
    fn raises_once_then_reminds_then_clears_with_hysteresis() {
        let mut s = AlertTracker::default();
        let t0 = Instant::now();

        let a = s.evaluate_reading(&reading(31.04, 50.0), &thresholds(), t0, REPEAT);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].condition, Condition::TempHigh);
        assert_eq!(a[0].state, AlertState::Raised);
        assert!(!a[0].reminder);
        assert_eq!(a[0].value, Some(31.0));
        assert_eq!(a[0].limit, Some(30.0));
        s.mark_sent(Condition::TempHigh, t0);

        // Still hot a minute later: suppressed.
        assert!(
            s.evaluate_reading(
                &reading(31.0, 50.0),
                &thresholds(),
                t0 + Duration::from_secs(60),
                REPEAT
            )
            .is_empty()
        );
        // Just under the limit but within hysteresis: still active, no clear.
        assert!(
            s.evaluate_reading(
                &reading(29.8, 50.0),
                &thresholds(),
                t0 + Duration::from_secs(120),
                REPEAT
            )
            .is_empty()
        );
        // An hour on: reminder.
        let a = s.evaluate_reading(&reading(31.0, 50.0), &thresholds(), t0 + REPEAT, REPEAT);
        assert_eq!(a.len(), 1);
        assert!(a[0].reminder);
        s.mark_sent(Condition::TempHigh, t0 + REPEAT);
        // Properly cool: cleared.
        let a = s.evaluate_reading(&reading(29.0, 50.0), &thresholds(), t0 + REPEAT * 2, REPEAT);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].state, AlertState::Cleared);
    }

    #[test]
    fn undelivered_alert_is_retried_and_silent_clear() {
        let mut s = AlertTracker::default();
        let t0 = Instant::now();
        assert_eq!(
            s.evaluate_reading(&reading(20.0, 30.0), &thresholds(), t0, REPEAT)
                .len(),
            1
        );
        // Not marked sent (broker unreachable): retried next cycle, not as a reminder.
        let a = s.evaluate_reading(&reading(20.0, 30.0), &thresholds(), t0, REPEAT);
        assert_eq!(a.len(), 1);
        assert!(!a[0].reminder);
        // Recovers before ever being delivered: no "cleared" spam.
        assert!(
            s.evaluate_reading(&reading(20.0, 50.0), &thresholds(), t0, REPEAT)
                .is_empty()
        );
    }

    #[test]
    fn sensor_offline_after_threshold_and_recovers() {
        let mut s = AlertTracker::default();
        let t0 = Instant::now();
        assert!(s.evaluate_sensor_failure(2, 3, "nack", t0, REPEAT).is_empty());
        let a = s.evaluate_sensor_failure(3, 3, "nack", t0, REPEAT);
        assert_eq!(a[0].condition, Condition::SensorOffline);
        assert_eq!(a[0].failures, Some(3));
        assert_eq!(a[0].error.as_deref(), Some("nack"));
        s.mark_sent(Condition::SensorOffline, t0);
        let a = s.evaluate_reading(&reading(20.0, 50.0), &thresholds(), t0, REPEAT);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].condition, Condition::SensorOffline);
        assert_eq!(a[0].state, AlertState::Cleared);
    }

    #[test]
    fn serializes_snake_case_and_omits_empty_fields() {
        let a = Alert::new(Condition::HumidityLow, (AlertState::Raised, false)).with_value(35.24, 40.0);
        let json = serde_json::to_value(&a).unwrap_or_default();
        assert_eq!(json["condition"], "humidity_low");
        assert_eq!(json["state"], "raised");
        assert_eq!(json["value"], 35.2);
        assert!(json.get("failures").is_none());
    }
}
