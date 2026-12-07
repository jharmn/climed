//! climed: a climate-sensor daemon. Reads a BME280 (temperature/humidity/pressure) or BMP280
//! (temperature/pressure) over I2C and publishes telemetry, status and threshold alerts to MQTT,
//! optionally through an in-process tailscale-rs node so the device needs no `tailscaled`.

mod alerts;
mod app;
mod config;
mod logbuf;
mod messaging;
mod payload;
mod sensor;
#[cfg(feature = "tailscale")]
mod tailnet;
mod transport;

use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};

use crate::config::{Config, SensorConfig};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Config file. Default: /boot/app_config.toml, then /boot/firmware/app_config.toml.
    #[arg(long, short, global = true, env = "CLIMED_CONFIG")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run continuously: read, publish and evaluate alerts every interval (default).
    Run,
    /// Take one reading and print it as JSON. No network. Uses the config's [sensor] section if a
    /// config file is given or found, otherwise the flags below.
    Read {
        /// I2C bus number (/dev/i2c-N).
        #[arg(long)]
        bus: Option<u8>,
        /// I2C address, e.g. 0x76 or 0x77.
        #[arg(long, value_parser = parse_address)]
        address: Option<u8>,
        /// Simulated readings, no hardware.
        #[arg(long)]
        mock: bool,
    },
    /// Validate the config and print the effective settings (secrets redacted).
    Check,
}

fn parse_address(s: &str) -> Result<u8, String> {
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u8::from_str_radix(hex, 16),
        None => s.parse(),
    };
    parsed.map_err(|e| format!("invalid I2C address {s:?}: {e}"))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let logs = logbuf::init();

    match cli.command.unwrap_or(Command::Run) {
        Command::Run => {
            let Some(config) = load_config(cli.config.as_deref()) else {
                return ExitCode::FAILURE;
            };
            tracing::info!(version = env!("CARGO_PKG_VERSION"), device = %config.device.name, "starting");
            app::run(config, logs, shutdown_signal()).await;
            ExitCode::SUCCESS
        }
        Command::Read { bus, address, mock } => {
            let mut sensor_cfg = match (&cli.config, Config::load(cli.config.as_deref())) {
                (_, Ok((c, _))) => c.sensor,
                // An explicitly named config that fails to load is an error; a missing default
                // one just means "use the flags".
                (Some(_), Err(e)) => {
                    tracing::error!(error = %e, "failed to load configuration");
                    return ExitCode::FAILURE;
                }
                (None, Err(_)) => SensorConfig::default(),
            };
            if let Some(b) = bus {
                sensor_cfg.i2c_bus = b;
            }
            if let Some(a) = address {
                sensor_cfg.i2c_address = a;
            }
            sensor_cfg.mock |= mock;

            let result = async {
                let sensor = app::open_sensor(&sensor_cfg).await?;
                app::with_sensor(&sensor, |s| s.read()).await
            }
            .await;
            match result {
                Ok(r) => {
                    println!("{}", payload::reading(&r));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    tracing::error!(error = %e, bus = sensor_cfg.i2c_bus, address = format_args!("{:#04x}", sensor_cfg.i2c_address), "read failed");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Check => {
            let Some(config) = load_config(cli.config.as_deref()) else {
                return ExitCode::FAILURE;
            };
            println!("{config:#?}");
            ExitCode::SUCCESS
        }
    }
}

fn load_config(path: Option<&std::path::Path>) -> Option<Config> {
    match Config::load(path) {
        Ok((config, path)) => {
            tracing::info!(path = %path.display(), "configuration loaded");
            Some(config)
        }
        Err(e) => {
            // Nothing useful can happen without config; exit and let the supervisor retry.
            tracing::error!(error = %e, "failed to load configuration");
            None
        }
    }
}

/// Resolves on SIGTERM (systemd stop) or SIGINT (Ctrl-C).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    r = tokio::signal::ctrl_c() => { let _ = r; }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot install SIGTERM handler");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
