//! Minimal MQTT 3.1.1 publisher.
//!
//! `rumqttc::EventLoop` can only dial OS sockets, so instead we run rumqttc's v4 packet codec
//! over any byte stream; in production that's a TCP stream from the embedded tailnet node.
//! Only what a telemetry publisher needs is implemented: CONNECT (with last will), QoS 1
//! PUBLISH, PINGREQ and DISCONNECT. Any I/O or protocol error poisons the session; the caller
//! drops it and reconnects.

use std::time::Duration;

use bytes::BytesMut;
use rumqttc::mqttbytes::{
    Error as CodecError, QoS,
    v4::{ConnAck, Connect, ConnectReturnCode, LastWill, Login, Packet, Publish},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, timeout},
};

const MAX_PACKET: usize = 64 * 1024;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
pub enum MqttError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("codec: {0}")]
    Codec(CodecError),
    #[error("broker refused connection: {0:?}")]
    Refused(ConnectReturnCode),
    #[error("broker closed the connection")]
    Closed,
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("unexpected packet from broker: {0}")]
    Unexpected(String),
}

impl From<CodecError> for MqttError {
    fn from(e: CodecError) -> Self {
        match e {
            CodecError::Io(io) => Self::Io(io),
            other => Self::Codec(other),
        }
    }
}

pub struct MqttOptions {
    pub client_id: String,
    pub keep_alive: Duration,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Retained message the broker publishes if we vanish without a DISCONNECT.
    pub last_will: Option<(String, Vec<u8>)>,
}

pub struct MqttSession<S> {
    stream: S,
    rx: BytesMut,
    tx: BytesMut,
    next_pkid: u16,
    keep_alive: Duration,
    last_sent: Instant,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> MqttSession<S> {
    pub async fn connect(stream: S, opts: &MqttOptions) -> Result<Self, MqttError> {
        let mut session = Self {
            stream,
            rx: BytesMut::with_capacity(1024),
            tx: BytesMut::with_capacity(1024),
            next_pkid: 1,
            keep_alive: opts.keep_alive,
            last_sent: Instant::now(),
        };

        let mut connect = Connect::new(opts.client_id.clone());
        connect.keep_alive = u16::try_from(opts.keep_alive.as_secs()).unwrap_or(u16::MAX);
        connect.clean_session = true;
        if let Some(user) = &opts.username {
            connect.login = Some(Login::new(user.clone(), opts.password.clone().unwrap_or_default()));
        }
        if let Some((topic, payload)) = &opts.last_will {
            connect.last_will = Some(LastWill::new(topic.clone(), payload.clone(), QoS::AtLeastOnce, true));
        }
        session.send(Packet::Connect(connect)).await?;

        match session.recv_timeout("CONNACK").await? {
            Packet::ConnAck(ConnAck {
                code: ConnectReturnCode::Success,
                ..
            }) => Ok(session),
            Packet::ConnAck(ConnAck { code, .. }) => Err(MqttError::Refused(code)),
            other => Err(MqttError::Unexpected(format!("{other:?}"))),
        }
    }

    /// Publish at QoS 1 and wait for the broker's PUBACK.
    pub async fn publish(&mut self, topic: &str, payload: impl Into<Vec<u8>>, retain: bool) -> Result<(), MqttError> {
        let pkid = self.next_pkid;
        // Packet id 0 is reserved.
        self.next_pkid = self.next_pkid.checked_add(1).unwrap_or(1);

        let mut publish = Publish::new(topic, QoS::AtLeastOnce, payload);
        publish.pkid = pkid;
        publish.retain = retain;
        self.send(Packet::Publish(publish)).await?;

        loop {
            match self.recv_timeout("PUBACK").await? {
                Packet::PubAck(ack) if ack.pkid == pkid => return Ok(()),
                Packet::PingResp => {}
                other => tracing::debug!(packet = ?other, "ignoring unexpected MQTT packet"),
            }
        }
    }

    /// Send a PINGREQ if we've been quiet for over half the keep-alive interval, so the broker
    /// doesn't drop us (and fire the last will) during e.g. a long sensor outage.
    pub async fn keep_alive(&mut self) -> Result<(), MqttError> {
        if self.last_sent.elapsed() < self.keep_alive / 2 {
            return Ok(());
        }
        self.send(Packet::PingReq).await?;
        loop {
            match self.recv_timeout("PINGRESP").await? {
                Packet::PingResp => return Ok(()),
                other => tracing::debug!(packet = ?other, "ignoring unexpected MQTT packet"),
            }
        }
    }

    /// Clean disconnect: the broker discards the last will.
    pub async fn disconnect(mut self) -> Result<(), MqttError> {
        self.send(Packet::Disconnect).await?;
        self.stream.shutdown().await?;
        Ok(())
    }

    async fn send(&mut self, packet: Packet) -> Result<(), MqttError> {
        self.tx.clear();
        packet.write(&mut self.tx, MAX_PACKET)?;
        timeout(RESPONSE_TIMEOUT, async {
            self.stream.write_all(&self.tx).await?;
            self.stream.flush().await
        })
        .await
        .map_err(|_| MqttError::Timeout("write"))??;
        self.last_sent = Instant::now();
        Ok(())
    }

    async fn recv_timeout(&mut self, what: &'static str) -> Result<Packet, MqttError> {
        timeout(RESPONSE_TIMEOUT, self.recv())
            .await
            .map_err(|_| MqttError::Timeout(what))?
    }

    async fn recv(&mut self) -> Result<Packet, MqttError> {
        loop {
            match Packet::read(&mut self.rx, MAX_PACKET) {
                Ok(packet) => return Ok(packet),
                Err(CodecError::InsufficientBytes(_)) => {
                    if self.stream.read_buf(&mut self.rx).await? == 0 {
                        return Err(MqttError::Closed);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use rumqttc::mqttbytes::v4::PubAck;
    use tokio::io::DuplexStream;

    use super::*;

    /// Tiny fake broker: reads one packet, returns it.
    async fn broker_recv(s: &mut DuplexStream, buf: &mut BytesMut) -> Packet {
        loop {
            match Packet::read(buf, MAX_PACKET) {
                Ok(p) => return p,
                Err(CodecError::InsufficientBytes(_)) => {
                    assert!(s.read_buf(buf).await.unwrap() > 0, "client hung up");
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    async fn broker_send(s: &mut DuplexStream, p: Packet) {
        let mut b = BytesMut::new();
        p.write(&mut b, MAX_PACKET).unwrap();
        s.write_all(&b).await.unwrap();
    }

    fn opts() -> MqttOptions {
        MqttOptions {
            client_id: "test".into(),
            keep_alive: Duration::from_secs(150),
            username: Some("u".into()),
            password: Some("p".into()),
            last_will: Some(("demo/status".into(), b"offline".to_vec())),
        }
    }

    #[tokio::test]
    async fn connect_publish_disconnect() {
        let (client, mut broker) = tokio::io::duplex(4096);

        let broker_task = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            match broker_recv(&mut broker, &mut buf).await {
                Packet::Connect(c) => {
                    assert_eq!(c.client_id, "test");
                    assert_eq!(c.keep_alive, 150);
                    assert_eq!(c.login.unwrap().username, "u");
                    let will = c.last_will.unwrap();
                    assert!(will.retain);
                    assert_eq!(&will.message[..], b"offline");
                }
                p => panic!("expected CONNECT, got {p:?}"),
            }
            broker_send(
                &mut broker,
                Packet::ConnAck(ConnAck::new(ConnectReturnCode::Success, false)),
            )
            .await;

            let pkid = match broker_recv(&mut broker, &mut buf).await {
                Packet::Publish(p) => {
                    assert_eq!(p.topic, "demo/telemetry");
                    assert_eq!(p.qos, QoS::AtLeastOnce);
                    assert_eq!(&p.payload[..], b"{}");
                    p.pkid
                }
                p => panic!("expected PUBLISH, got {p:?}"),
            };
            // An interleaved PINGRESP must be tolerated.
            broker_send(&mut broker, Packet::PingResp).await;
            broker_send(&mut broker, Packet::PubAck(PubAck::new(pkid))).await;

            assert!(matches!(broker_recv(&mut broker, &mut buf).await, Packet::Disconnect));
        });

        let mut s = MqttSession::connect(client, &opts()).await.unwrap();
        s.publish("demo/telemetry", b"{}".to_vec(), false).await.unwrap();
        s.disconnect().await.unwrap();
        broker_task.await.unwrap();
    }

    #[tokio::test]
    async fn refused_connection_is_an_error() {
        let (client, mut broker) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut buf = BytesMut::new();
            broker_recv(&mut broker, &mut buf).await;
            broker_send(
                &mut broker,
                Packet::ConnAck(ConnAck::new(ConnectReturnCode::BadUserNamePassword, false)),
            )
            .await;
        });
        match MqttSession::connect(client, &opts()).await {
            Err(MqttError::Refused(ConnectReturnCode::BadUserNamePassword)) => {}
            Err(e) => panic!("unexpected error {e}"),
            Ok(_) => panic!("expected refusal"),
        }
    }

    #[tokio::test]
    async fn broker_hangup_is_closed() {
        let (client, broker) = tokio::io::duplex(4096);
        drop(broker);
        assert!(MqttSession::connect(client, &opts()).await.is_err());
    }
}
