//! The long-running daemon loop.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::time::{Instant, MissedTickBehavior};

use crate::{
    alerts::AlertTracker,
    config::Config,
    logbuf::LogBuffer,
    messaging::mqtt::{MqttError, MqttOptions, MqttSession},
    payload,
    sensor::{self, Sensor, SensorError},
    transport::{BoxStream, Transport, TransportError},
};

type Mqtt = MqttSession<BoxStream>;
pub type SharedSensor = Arc<Mutex<Box<dyn Sensor>>>;

const MQTT_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Re-open the I2C device after this many consecutive failed reads.
const SENSOR_REINIT_EVERY: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("network: {0}")]
    Transport(#[from] TransportError),
    #[error("mqtt: {0}")]
    Mqtt(#[from] MqttError),
}

/// Open and initialise the configured sensor.
pub async fn open_sensor(cfg: &crate::config::SensorConfig) -> Result<SharedSensor, SensorError> {
    let sensor = Arc::new(Mutex::new(sensor::create(cfg)?));
    with_sensor(&sensor, |s| s.reinit()).await?;
    Ok(sensor)
}

/// Run blocking I2C work off the async workers.
pub async fn with_sensor<T: Send + 'static>(
    sensor: &SharedSensor,
    f: impl FnOnce(&mut dyn Sensor) -> Result<T, SensorError> + Send + 'static,
) -> Result<T, SensorError> {
    let sensor = Arc::clone(sensor);
    tokio::task::spawn_blocking(move || {
        let mut guard = sensor
            .lock()
            .map_err(|_| SensorError::I2c("sensor mutex poisoned".into()))?;
        f(guard.as_mut())
    })
    .await
    .map_err(|e| SensorError::I2c(format!("sensor task failed: {e}")))?
}

async fn connect_mqtt(
    transport: &Transport,
    config: &Config,
    keep_alive: Duration,
    last_will: bool,
) -> Result<Mqtt, AppError> {
    let cfg = &config.mqtt;
    let stream = transport
        .tcp_connect(&cfg.broker_address, cfg.port, MQTT_CONNECT_TIMEOUT)
        .await?;
    let opts = MqttOptions {
        client_id: cfg.client_id.clone(),
        keep_alive,
        username: cfg.username.clone(),
        password: cfg.password.clone(),
        last_will: last_will.then(|| {
            (
                cfg.topic("status"),
                payload::status(&config.device.name, "offline", None).into_bytes(),
            )
        }),
    };
    Ok(MqttSession::connect(stream, &opts).await?)
}

/// Long-running mode: read, publish, evaluate alerts every interval until `shutdown` resolves.
pub async fn run(config: Config, logs: LogBuffer, shutdown: impl Future<Output = ()>) {
    let sensor = match sensor::create(&config.sensor) {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(e) => {
            tracing::error!(error = %e, "cannot create sensor");
            return;
        }
    };
    if let Err(e) = with_sensor(&sensor, |s| s.reinit()).await {
        tracing::error!(error = %e, "sensor initialisation failed; will keep retrying");
    }

    let mut shutdown = std::pin::pin!(shutdown);
    let transport = tokio::select! {
        t = Transport::connect_with_retry(&config) => t,
        () = &mut shutdown => {
            tracing::info!("shutdown requested before the network came up");
            return;
        }
    };

    let mut app = App {
        config,
        transport,
        sensor,
        logs,
        mqtt: None,
        alerts: AlertTracker::default(),
        sensor_failures: 0,
    };

    let mut ticker = tokio::time::interval(app.config.interval());
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            () = &mut shutdown => break,
        }
        // A cycle is bounded by its internal timeouts; let it finish rather than abandoning
        // an MQTT exchange halfway.
        app.cycle().await;
    }

    tracing::info!("shutting down");
    app.shutdown().await;
}

struct App {
    config: Config,
    transport: Transport,
    sensor: SharedSensor,
    logs: LogBuffer,
    mqtt: Option<Mqtt>,
    alerts: AlertTracker,
    sensor_failures: u32,
}

impl App {
    fn device(&self) -> &str {
        &self.config.device.name
    }

    async fn cycle(&mut self) {
        self.ensure_mqtt().await;

        let now = Instant::now();
        let repeat = self.config.alerts.repeat_after();
        let pending = match with_sensor(&self.sensor, |s| s.read()).await {
            Ok(reading) => {
                if self.sensor_failures > 0 {
                    tracing::info!(after_failures = self.sensor_failures, "sensor recovered");
                }
                self.sensor_failures = 0;
                tracing::info!(
                    temp_c = format_args!("{:.2}", reading.temperature_c),
                    humidity_pct = reading.humidity_pct.map(|h| format!("{h:.1}")),
                    pressure_hpa = format_args!("{:.1}", reading.pressure_hpa),
                    "reading"
                );
                let topic = self.config.mqtt.topic("telemetry");
                self.publish(&topic, payload::telemetry(self.device(), &reading), false)
                    .await;
                self.alerts
                    .evaluate_reading(&reading, &self.config.thresholds, now, repeat)
            }
            Err(e) => {
                self.sensor_failures = self.sensor_failures.saturating_add(1);
                tracing::warn!(error = %e, consecutive = self.sensor_failures, "sensor read failed");
                if self.sensor_failures.is_multiple_of(SENSOR_REINIT_EVERY) {
                    match with_sensor(&self.sensor, |s| s.reinit()).await {
                        Ok(()) => tracing::info!("sensor re-initialised"),
                        Err(e) => tracing::warn!(error = %e, "sensor re-initialisation failed"),
                    }
                }
                self.alerts.evaluate_sensor_failure(
                    self.sensor_failures,
                    self.config.alerts.sensor_failure_alert_after,
                    &e.to_string(),
                    now,
                    repeat,
                )
            }
        };

        for alert in pending {
            tracing::warn!(
                condition = alert.condition.as_str(),
                state = alert.state.as_str(),
                reminder = alert.reminder,
                value = alert.value,
                limit = alert.limit,
                "alert"
            );
            let topic = self
                .config
                .mqtt
                .topic(&format!("alert/{}/{}", alert.condition.as_str(), alert.state.as_str()));
            let body = payload::alert(self.device(), &alert);
            // Undelivered raised alerts stay pending and are retried next cycle.
            if self.publish(&topic, body, false).await && alert.state == crate::alerts::AlertState::Raised {
                self.alerts.mark_sent(alert.condition, now);
            }
        }

        self.flush_logs().await;

        if let Some(m) = &mut self.mqtt
            && let Err(e) = m.keep_alive().await
        {
            tracing::warn!(error = %e, "mqtt keep-alive failed");
            self.mqtt = None;
        }
    }

    async fn ensure_mqtt(&mut self) {
        if self.mqtt.is_some() {
            return;
        }
        // Keep-alive comfortably longer than the publish interval, since each cycle's
        // publish doubles as the keep-alive.
        let keep_alive = self.config.interval().saturating_mul(2) + Duration::from_secs(30);
        let broker = format!("{}:{}", self.config.mqtt.broker_address, self.config.mqtt.port);
        match connect_mqtt(&self.transport, &self.config, keep_alive, true).await {
            Ok(session) => {
                tracing::info!(%broker, "mqtt connected");
                self.mqtt = Some(session);
                let topic = self.config.mqtt.topic("status");
                let online = payload::status(self.device(), "online", self.transport.tailnet_ip());
                self.publish(&topic, online, true).await;
            }
            Err(e) => tracing::warn!(error = %e, %broker, "mqtt connect failed"),
        }
    }

    /// Publish if connected; on failure drop the session so the next cycle reconnects.
    async fn publish(&mut self, topic: &str, payload: String, retain: bool) -> bool {
        let Some(m) = &mut self.mqtt else { return false };
        match m.publish(topic, payload, retain).await {
            Ok(()) => true,
            Err(e) => {
                self.mqtt = None;
                tracing::warn!(error = %e, topic, "mqtt publish failed; will reconnect");
                false
            }
        }
    }

    /// Ship buffered warnings/errors to `<prefix>/status/log`.
    async fn flush_logs(&mut self) {
        if self.mqtt.is_none() {
            return;
        }
        let lines = self.logs.drain();
        if lines.is_empty() {
            return;
        }
        let topic = self.config.mqtt.topic("status/log");
        if !self.publish(&topic, payload::logs(self.device(), &lines), false).await {
            self.logs.restore(lines);
        }
    }

    async fn shutdown(mut self) {
        let topic = self.config.mqtt.topic("status");
        let offline = payload::status(self.device(), "offline", None);
        self.publish(&topic, offline, true).await;
        if let Some(m) = self.mqtt.take()
            && let Err(e) = m.disconnect().await
        {
            tracing::debug!(error = %e, "mqtt disconnect");
        }
        self.transport.shutdown().await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use bytes::BytesMut;
    use rumqttc::mqttbytes::v4::{ConnAck, ConnectReturnCode, Packet, PubAck};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    async fn recv(s: &mut tokio::net::TcpStream, buf: &mut BytesMut) -> Packet {
        loop {
            match Packet::read(buf, 64 * 1024) {
                Ok(p) => return p,
                Err(rumqttc::mqttbytes::Error::InsufficientBytes(_)) => {
                    assert!(s.read_buf(buf).await.unwrap() > 0, "client hung up");
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    async fn send(s: &mut tokio::net::TcpStream, p: Packet) {
        let mut b = BytesMut::new();
        p.write(&mut b, 64 * 1024).unwrap();
        s.write_all(&b).await.unwrap();
    }

    /// MQTT over the OS-network transport end to end, against a fake broker.
    #[tokio::test]
    async fn mqtt_over_os_network() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let broker = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = BytesMut::new();
            match recv(&mut s, &mut buf).await {
                Packet::Connect(c) => {
                    assert_eq!(c.client_id, "shed");
                    let will = c.last_will.unwrap();
                    assert_eq!(will.topic, "climed/shed/status");
                    assert!(will.retain);
                }
                p => panic!("expected CONNECT, got {p:?}"),
            }
            send(&mut s, Packet::ConnAck(ConnAck::new(ConnectReturnCode::Success, false))).await;
            let publish = match recv(&mut s, &mut buf).await {
                Packet::Publish(p) => p,
                p => panic!("expected PUBLISH, got {p:?}"),
            };
            send(&mut s, Packet::PubAck(PubAck::new(publish.pkid))).await;
            assert!(matches!(recv(&mut s, &mut buf).await, Packet::Disconnect));
            publish
        });

        let dir = std::env::temp_dir().join(format!("gh-app-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app_config.toml");
        std::fs::write(
            &path,
            format!(
                r#"
[device]
name = "shed"
[mqtt]
broker_address = "localhost"
port = {port}
[thresholds]
temp_max_c = 30.0
temp_min_c = 15.0
humidity_min_pct = 40.0
"#
            ),
        )
        .unwrap();
        let config = Config::from_file(&path).ok().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let transport = Transport::connect(&config).await.unwrap();
        assert!(transport.tailnet_ip().is_none());
        let mut mqtt = connect_mqtt(&transport, &config, Duration::from_secs(150), true)
            .await
            .unwrap();
        let reading = crate::sensor::Reading {
            temperature_c: 21.456,
            humidity_pct: Some(50.0),
            pressure_hpa: 1000.0,
        };
        mqtt.publish(
            &config.mqtt.topic("telemetry"),
            payload::telemetry("shed", &reading),
            false,
        )
        .await
        .unwrap();
        mqtt.disconnect().await.unwrap();

        let publish = broker.await.unwrap();
        assert_eq!(publish.topic, "climed/shed/telemetry");
        assert!(!publish.retain);
        let body: serde_json::Value = serde_json::from_slice(&publish.payload).unwrap();
        assert_eq!(body["device"], "shed");
        assert_eq!(body["temperature_c"], 21.46);
    }
}
