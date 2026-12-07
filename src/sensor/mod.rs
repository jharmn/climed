//! Environmental sensor abstraction.

#[cfg(target_os = "linux")]
mod bme280;
mod mock;

use serde::Serialize;

use crate::config::SensorConfig;

pub use mock::MockSensor;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Reading {
    pub temperature_c: f64,
    /// `None` when the sensor can't measure humidity (BMP280).
    pub humidity_pct: Option<f64>,
    pub pressure_hpa: f64,
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum SensorError {
    #[error("I2C error: {0}")]
    I2c(String),
    #[error("unexpected chip id 0x{0:02x} (expected 0x60 for a BME280 or 0x58 for a BMP280)")]
    WrongChip(u8),
    #[error("implausible reading: {0}")]
    Implausible(String),
    #[error("hardware sensor not supported on this platform; set [sensor] mock = true")]
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Unsupported,
}

/// A source of readings. Implementations are blocking; call them from `spawn_blocking`.
pub trait Sensor: Send {
    fn read(&mut self) -> Result<Reading, SensorError>;

    /// Re-open and re-initialise the device after errors (e.g. a loose cable was reseated).
    fn reinit(&mut self) -> Result<(), SensorError>;
}

/// Construct the configured sensor. It is not yet initialised; call [`Sensor::reinit`] first.
pub fn create(cfg: &SensorConfig) -> Result<Box<dyn Sensor>, SensorError> {
    if cfg.mock {
        return Ok(Box::new(MockSensor::new()));
    }
    open_hardware(cfg)
}

#[cfg(target_os = "linux")]
fn open_hardware(cfg: &SensorConfig) -> Result<Box<dyn Sensor>, SensorError> {
    Ok(Box::new(bme280::Bme280::new(cfg.i2c_bus, cfg.i2c_address)))
}

#[cfg(not(target_os = "linux"))]
fn open_hardware(_cfg: &SensorConfig) -> Result<Box<dyn Sensor>, SensorError> {
    Err(SensorError::Unsupported)
}

/// Reject values outside the BME280's operating range; these indicate a bus glitch rather than
/// a real reading and must not trigger alerts.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn check_plausible(r: Reading) -> Result<Reading, SensorError> {
    let ok = r.temperature_c.is_finite()
        && r.pressure_hpa.is_finite()
        && r.humidity_pct
            .is_none_or(|h| h.is_finite() && (0.0..=100.0).contains(&h))
        && (-40.0..=85.0).contains(&r.temperature_c)
        && (300.0..=1100.0).contains(&r.pressure_hpa);
    if ok {
        Ok(r)
    } else {
        Err(SensorError::Implausible(format!("{r:?}")))
    }
}
