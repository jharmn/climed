use std::time::Instant;

use super::{Reading, Sensor, SensorError};

/// Simulated sensor producing a slow daily-ish temperature swing, for bench testing without
/// hardware attached.
pub struct MockSensor {
    start: Instant,
}

impl MockSensor {
    pub fn new() -> Self {
        Self { start: Instant::now() }
    }
}

impl Sensor for MockSensor {
    fn read(&mut self) -> Result<Reading, SensorError> {
        // One full cycle every 30 minutes so threshold crossings show up during testing.
        let phase = self.start.elapsed().as_secs_f64() / 1800.0 * std::f64::consts::TAU;
        Ok(Reading {
            temperature_c: 22.0 + 10.0 * phase.sin(),
            humidity_pct: Some(55.0 - 20.0 * phase.sin()),
            pressure_hpa: 1013.25,
        })
    }

    fn reinit(&mut self) -> Result<(), SensorError> {
        Ok(())
    }
}
