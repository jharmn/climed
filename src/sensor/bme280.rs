//! BME280 over Linux I2C (`/dev/i2c-N`) via the `bme280` crate and `linux-embedded-hal`, so it
//! runs on any Linux board with I2C (Raspberry Pi, BeagleBone, Orange Pi, a PC with a USB-I2C
//! adapter, ...).

use std::time::Duration;

use bme280::i2c::BME280;
use embedded_hal::i2c::I2c as _;
use linux_embedded_hal::{Delay, I2cdev};

use super::{Reading, Sensor, SensorError, check_plausible};

const REG_CHIP_ID: u8 = 0xD0;
const CHIP_ID_BME280: u8 = 0x60;

pub struct Bme280 {
    bus: u8,
    address: u8,
    dev: Option<BME280<I2cdev>>,
}

impl Bme280 {
    /// Create an uninitialised handle; call [`Sensor::reinit`] before reading. Kept separate
    /// so the appliance can start (and report) even when the sensor is unplugged at boot.
    pub fn new(bus: u8, address: u8) -> Self {
        Self {
            bus,
            address,
            dev: None,
        }
    }
}

fn bus_err(e: impl std::fmt::Display) -> SensorError {
    SensorError::I2c(e.to_string())
}

fn driver_err<E: std::fmt::Debug>(e: bme280::Error<E>) -> SensorError {
    SensorError::I2c(format!("{e:?}"))
}

impl Sensor for Bme280 {
    fn reinit(&mut self) -> Result<(), SensorError> {
        self.dev = None;

        let path = format!("/dev/i2c-{}", self.bus);
        let mut i2c = I2cdev::new(&path).map_err(|e| SensorError::I2c(format!("{path}: {e}")))?;
        // The driver also accepts a BMP280, which has no humidity sensor and reports 0%; that
        // would raise false low-humidity alerts, so refuse it up front.
        let mut id = [0u8; 1];
        i2c.write_read(self.address, &[REG_CHIP_ID], &mut id).map_err(bus_err)?;
        if id[0] != CHIP_ID_BME280 {
            return Err(SensorError::WrongChip(id[0]));
        }

        let mut dev = BME280::new(i2c, self.address);
        dev.init(&mut Delay).map_err(driver_err)?;
        std::thread::sleep(Duration::from_millis(10));
        self.dev = Some(dev);
        Ok(())
    }

    fn read(&mut self) -> Result<Reading, SensorError> {
        let dev = self
            .dev
            .as_mut()
            .ok_or_else(|| SensorError::I2c("sensor not initialised".into()))?;
        let m = dev.measure(&mut Delay).map_err(driver_err)?;
        check_plausible(Reading {
            temperature_c: f64::from(m.temperature),
            humidity_pct: f64::from(m.humidity),
            pressure_hpa: f64::from(m.pressure) / 100.0,
        })
    }
}
