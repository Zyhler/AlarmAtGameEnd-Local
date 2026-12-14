use super::{GAME_NAME, LeagueError, Lockfile, status_from_gameflow_phase};
use crate::game::GameStatus;
use alarm_extension_sdk::Event;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use native_tls::TlsConnector;
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, Message, WebSocket};

const GAMEFLOW_ENDPOINT: &str = "/lol-gameflow/v1/gameflow-phase";
const GAMEFLOW_TOPIC: &str = "OnJsonApiEvent_lol-gameflow_v1_gameflow-phase";
// Bound connection setup and the one state request made after subscribing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
// Allow shutdown/configuration changes without waiting for a League event.
const READ_TIMEOUT: Duration = Duration::from_millis(250);
// A quiet game can last indefinitely; WebSocket pongs distinguish silence from a dead peer.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
// Champion-select snapshots are larger than the alarm's phase events but remain bounded.
const MAX_EVENT_BYTES: usize = 1024 * 1024;

pub(super) struct LeagueConnector {
    client: Client,
    tls: TlsConnector,
}

impl LeagueConnector {
    pub(super) fn new() -> Result<Self, LeagueError> {
        // LCU uses a self-signed certificate. Both transports are restricted to loopback;
        // redirects and proxies must not receive the lockfile credentials.
        let client = Client::builder()
            .timeout(CONNECT_TIMEOUT)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(true)
            .build()?;
        let tls = TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()?;
        Ok(Self { client, tls })
    }

    pub(super) fn connect(
        &self,
        lockfile: &Lockfile,
    ) -> Result<(LeagueConnection, GameStatus), LeagueError> {
        let scheme = match lockfile.protocol.as_str() {
            "https" => "wss",
            "http" => "ws",
            _ => return Err(LeagueError::InvalidProtocol),
        };
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, lockfile.port));
        let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
        stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        let mut authorization = HeaderValue::from_str(&format!(
            "Basic {}",
            STANDARD.encode(format!("riot:{}", lockfile.password))
        ))?;
        authorization.set_sensitive(true);
        let mut request =
            format!("{scheme}://127.0.0.1:{}/", lockfile.port).into_client_request()?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, authorization.clone());
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("wamp"));
        let config = WebSocketConfig::default()
            .read_buffer_size(4096)
            .max_message_size(Some(MAX_EVENT_BYTES))
            .max_frame_size(Some(MAX_EVENT_BYTES));
        let (mut socket, _) = tungstenite::client_tls_with_config(
            request,
            stream,
            Some(config),
            Some(Connector::NativeTls(self.tls.clone())),
        )
        .map_err(|error| match error {
            HandshakeError::Failure(error) => LeagueError::from(error),
            HandshakeError::Interrupted(_) => LeagueError::Io(std::io::Error::new(
                ErrorKind::TimedOut,
                "League WebSocket handshake timed out",
            )),
        })?;
        socket.send(Message::text(format!(r#"[5,"{GAMEFLOW_TOPIC}"]"#)))?;

        // Subscribe first so changes during the snapshot request remain queued on the socket.
        let response = self
            .client
            .get(format!(
                "{}://127.0.0.1:{}{GAMEFLOW_ENDPOINT}",
                lockfile.protocol, lockfile.port
            ))
            .header(AUTHORIZATION, authorization)
            .send()?;
        if !response.status().is_success() {
            return Err(LeagueError::HttpStatus(response.status()));
        }
        let phase = response.json::<String>()?;
        let mut initial = status_from_gameflow_phase(phase.clone());
        match socket.get_mut() {
            MaybeTlsStream::Plain(stream) => stream.set_read_timeout(Some(READ_TIMEOUT))?,
            MaybeTlsStream::NativeTls(stream) => {
                stream.get_mut().set_read_timeout(Some(READ_TIMEOUT))?
            }
            _ => return Err(LeagueError::InvalidProtocol),
        }
        let mut connection = LeagueConnection {
            socket,
            next_ping: Instant::now() + HEARTBEAT_INTERVAL,
            pong_deadline: None,
            client: self.client.clone(),
            lockfile: lockfile.clone(),
            subscriptions: BTreeSet::new(),
            events: Vec::new(),
            phase: phase.clone(),
        };
        connection.events.push((
            GAMEFLOW_ENDPOINT.to_owned(),
            "Update".to_owned(),
            serde_json::Value::String(phase),
        ));
        // Apply queued updates before publishing the snapshot, which may already be old.
        let sync_deadline = Instant::now() + CONNECT_TIMEOUT;
        while Instant::now() < sync_deadline {
            match connection.read_message()? {
                Incoming::Status(updated) => initial = updated,
                Incoming::Idle => break,
                Incoming::Control => {}
            }
        }
        Ok((connection, initial))
    }
}

pub(super) struct LeagueConnection {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_ping: Instant,
    pong_deadline: Option<Instant>,
    client: Client,
    lockfile: Lockfile,
    subscriptions: BTreeSet<String>,
    events: Vec<(String, String, serde_json::Value)>,
    phase: String,
}

impl LeagueConnection {
    pub(super) fn set_subscriptions(&mut self, endpoints: &[String]) -> Result<(), LeagueError> {
        if endpoints.iter().any(|uri| uri == GAMEFLOW_ENDPOINT) {
            self.events.push((
                GAMEFLOW_ENDPOINT.to_owned(),
                "Update".to_owned(),
                serde_json::Value::String(self.phase.clone()),
            ));
        }
        let desired: BTreeSet<_> = endpoints
            .iter()
            .filter(|uri| uri.as_str() != GAMEFLOW_ENDPOINT)
            .filter(|uri| {
                matches!(
                    uri.as_str(),
                    "/lol-summoner/v1/current-summoner" | "/lol-champ-select/v1/session"
                )
            })
            .cloned()
            .collect();
        for uri in self.subscriptions.difference(&desired) {
            let topic = format!("OnJsonApiEvent{}", uri.replace('/', "_"));
            self.socket
                .send(Message::text(format!(r#"[6,"{topic}"]"#)))?;
        }
        // Identity arrives before champion-select snapshots so addons can confirm the source account.
        let mut added: Vec<_> = desired.difference(&self.subscriptions).cloned().collect();
        added.sort_by_key(|uri| !uri.contains("current-summoner"));
        for uri in added {
            let topic = format!("OnJsonApiEvent{}", uri.replace('/', "_"));
            self.socket
                .send(Message::text(format!(r#"[5,"{topic}"]"#)))?;
            let response = self
                .client
                .get(format!(
                    "{}://127.0.0.1:{}{uri}",
                    self.lockfile.protocol, self.lockfile.port
                ))
                .basic_auth("riot", Some(&self.lockfile.password))
                .send()?;
            if response.status().is_success() {
                let mut bytes = Vec::new();
                response
                    .take(MAX_EVENT_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > MAX_EVENT_BYTES {
                    return Err(LeagueError::InvalidEvent);
                }
                let data = serde_json::from_slice(&bytes).map_err(|_| LeagueError::InvalidEvent)?;
                self.events.push((uri, "Update".to_owned(), data));
            } else if response.status() == reqwest::StatusCode::NOT_FOUND {
                self.events
                    .push((uri, "Delete".to_owned(), serde_json::Value::Null));
            } else {
                return Err(LeagueError::HttpStatus(response.status()));
            }
        }
        self.subscriptions = desired;
        Ok(())
    }

    pub(super) fn drain_events(&mut self, generation: u64) -> Vec<Event> {
        std::mem::take(&mut self.events)
            .into_iter()
            .map(|(uri, event_type, data)| Event::League {
                uri,
                event_type,
                data,
                generation,
            })
            .collect()
    }

    pub(super) fn receive(&mut self) -> Result<Option<GameStatus>, LeagueError> {
        let now = Instant::now();
        if self.pong_deadline.is_some_and(|deadline| now >= deadline) {
            return Err(LeagueError::HeartbeatTimeout);
        }
        if self.pong_deadline.is_none() && now >= self.next_ping {
            self.socket.send(Message::Ping(Vec::new().into()))?;
            self.pong_deadline = Some(now + HEARTBEAT_TIMEOUT);
        }
        match self.read_message()? {
            Incoming::Status(status) => Ok(Some(status)),
            Incoming::Idle | Incoming::Control => Ok(None),
        }
    }

    fn read_message(&mut self) -> Result<Incoming, LeagueError> {
        match self.socket.read() {
            Ok(Message::Text(text)) => {
                let frame: serde_json::Value =
                    serde_json::from_str(&text).map_err(|_| LeagueError::InvalidEvent)?;
                if frame[0] == 8
                    && let Ok(event) = serde_json::from_value::<ApiEvent>(frame[2].clone())
                    && (event.uri == GAMEFLOW_ENDPOINT || self.subscriptions.contains(&event.uri))
                {
                    if event.uri == GAMEFLOW_ENDPOINT
                        && let Some(phase) = event.data.as_str()
                    {
                        self.phase = phase.to_owned();
                    }
                    self.events.push((event.uri, event.event_type, event.data));
                }
                Ok(gameflow_event(&text)?
                    .map(Incoming::Status)
                    .unwrap_or(Incoming::Control))
            }
            Ok(Message::Pong(_)) => {
                self.pong_deadline = None;
                self.next_ping = Instant::now() + HEARTBEAT_INTERVAL;
                Ok(Incoming::Control)
            }
            Ok(Message::Close(_)) => {
                let _ = self.socket.flush();
                Err(tungstenite::Error::ConnectionClosed.into())
            }
            Ok(_) => Ok(Incoming::Control),
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                Ok(Incoming::Idle)
            }
            Err(error) => Err(error.into()),
        }
    }
}

enum Incoming {
    Status(GameStatus),
    Idle,
    Control,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiEvent {
    uri: String,
    event_type: String,
    data: serde_json::Value,
}

fn gameflow_event(text: &str) -> Result<Option<GameStatus>, LeagueError> {
    // WAMP v1 uses [8, topic, payload] for events and [0, ...] for its welcome frame.
    let message: serde_json::Value =
        serde_json::from_str(text).map_err(|_| LeagueError::InvalidEvent)?;
    let Some(frame) = message.as_array() else {
        return Err(LeagueError::InvalidEvent);
    };
    if frame.first().and_then(serde_json::Value::as_u64) != Some(8) {
        return Ok(None);
    }
    if frame.get(1).and_then(serde_json::Value::as_str) != Some(GAMEFLOW_TOPIC) {
        return Ok(None);
    }
    let event: ApiEvent =
        serde_json::from_value(frame.get(2).cloned().ok_or(LeagueError::InvalidEvent)?)
            .map_err(|_| LeagueError::InvalidEvent)?;
    if event.uri != GAMEFLOW_ENDPOINT {
        return Ok(None);
    }
    match event.event_type.as_str() {
        "Create" | "Update" => {
            let phase = event.data.as_str().ok_or(LeagueError::InvalidEvent)?;
            Ok(Some(status_from_gameflow_phase(phase.to_owned())))
        }
        "Delete" => Ok(Some(GameStatus::unavailable(
            GAME_NAME,
            "League gameflow state removed",
        ))),
        _ => Err(LeagueError::InvalidEvent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use tungstenite::protocol::Role;

    fn connected_pair() -> (LeagueConnection, WebSocket<TcpStream>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let stream = TcpStream::connect(listener.local_addr().expect("test address"))
            .expect("connect test socket");
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .expect("client read timeout");
        let (peer, _) = listener.accept().expect("accept test socket");
        peer.set_read_timeout(Some(CONNECT_TIMEOUT))
            .expect("server read timeout");
        (
            LeagueConnection {
                socket: WebSocket::from_raw_socket(
                    MaybeTlsStream::Plain(stream),
                    Role::Client,
                    None,
                ),
                next_ping: Instant::now(),
                pong_deadline: None,
                client: Client::new(),
                lockfile: super::super::parse_lockfile("LeagueClient:1:1234:test:http")
                    .expect("test lockfile"),
                subscriptions: BTreeSet::new(),
                events: Vec::new(),
                phase: "None".to_owned(),
            },
            WebSocket::from_raw_socket(peer, Role::Server, None),
        )
    }

    #[test]
    fn quiet_connection_stays_usable_after_a_heartbeat_reply() {
        let (mut connection, mut server) = connected_pair();
        assert!(connection.receive().expect("send heartbeat").is_none());
        assert!(matches!(
            server.read().expect("receive ping"),
            Message::Ping(_)
        ));
        server.flush().expect("send automatic pong");
        assert!(
            connection
                .receive()
                .expect("receive heartbeat reply")
                .is_none()
        );
        assert!(
            connection.pong_deadline.is_none(),
            "reply clears the heartbeat deadline"
        );
        server.send(Message::text(r#"[8,"OnJsonApiEvent_lol-gameflow_v1_gameflow-phase",{"uri":"/lol-gameflow/v1/gameflow-phase","eventType":"Update","data":"EndOfGame"}]"#)).expect("send game-end event");
        assert_eq!(
            connection
                .receive()
                .expect("receive game end")
                .expect("phase update")
                .activity(),
            crate::alarm::GameActivity::Inactive
        );
    }

    #[test]
    fn missing_heartbeat_reply_invalidates_the_connection() {
        let (mut connection, _server) = connected_pair();
        assert!(connection.receive().expect("send heartbeat").is_none());
        connection.pong_deadline = Some(Instant::now());
        assert!(matches!(
            connection.receive(),
            Err(LeagueError::HeartbeatTimeout)
        ));
    }

    #[test]
    fn unrelated_events_and_welcome_do_not_change_game_activity() {
        for message in [
            r#"[0,"session",1,"LCU"]"#,
            r#"[8,"OnJsonApiEvent_lol-lobby_v2_lobby",{"data":"EndOfGame"}]"#,
        ] {
            assert!(
                gameflow_event(message)
                    .expect("valid unrelated frame")
                    .is_none()
            );
        }
    }
}
