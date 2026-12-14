use alarm_at_game_end::alarm::{Alarm, AlarmEngine, GameActivity};
use alarm_at_game_end::game::{GameDetectionConfig, GameDetector};
use alarm_at_game_end::league::LeagueDetector;
use chrono::{Duration as ChronoDuration, Local};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tungstenite::handshake::server::{Callback, ErrorResponse, Request, Response};
use tungstenite::{Message, WebSocket};

const PHASE_URI: &str = "/lol-gameflow/v1/gameflow-phase";
const TOPIC: &str = "OnJsonApiEvent_lol-gameflow_v1_gameflow-phase";

enum Action {
    Phase(&'static str),
    Raw(&'static str),
    Disconnect,
    Stop,
}

#[derive(Default)]
struct Counts {
    snapshots: usize,
    subscriptions: usize,
    disconnected: usize,
    connections: usize,
    unsubscriptions: usize,
}

struct FakeLeague {
    lockfile: PathBuf,
    commands: Sender<Action>,
    counts: Arc<Mutex<Counts>>,
    worker: Option<JoinHandle<()>>,
}

impl FakeLeague {
    fn start(initial: &'static str) -> Self {
        Self::start_with_queued_event(initial, None)
    }

    fn start_with_queued_event(initial: &'static str, queued: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake League server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = listener.local_addr().expect("server address").port();
        let lockfile = std::env::temp_dir().join(format!(
            "league-subscription-{}.lock",
            rand::random::<u64>()
        ));
        fs::write(
            &lockfile,
            format!("LeagueClient:1234:{port}:test-secret:http"),
        )
        .expect("write test lockfile");
        let (commands, receiver) = mpsc::channel();
        let counts = Arc::new(Mutex::new(Counts::default()));
        let server_counts = Arc::clone(&counts);
        let worker = thread::spawn(move || {
            run_fake_league(listener, initial, queued, receiver, server_counts)
        });
        Self {
            lockfile,
            commands,
            counts,
            worker: Some(worker),
        }
    }

    fn detector(&self) -> LeagueDetector {
        LeagueDetector::new(Some(self.lockfile.clone())).expect("start League detector")
    }

    fn send(&self, action: Action) {
        self.commands
            .send(action)
            .expect("fake League server running");
    }
}

impl Drop for FakeLeague {
    fn drop(&mut self) {
        let _ = self.commands.send(Action::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.lockfile);
    }
}

struct WampHandshake;

impl Callback for WampHandshake {
    fn on_request(
        self,
        request: &Request,
        mut response: Response,
    ) -> Result<Response, ErrorResponse> {
        assert_eq!(request.headers()["sec-websocket-protocol"], "wamp");
        response.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            "wamp".parse().expect("protocol header"),
        );
        Ok(response)
    }
}

fn run_fake_league(
    listener: TcpListener,
    mut phase: &'static str,
    queued: Option<&'static str>,
    commands: Receiver<Action>,
    counts: Arc<Mutex<Counts>>,
) {
    let mut socket: Option<WebSocket<TcpStream>> = None;
    loop {
        while let Ok(command) = commands.try_recv() {
            match command {
                Action::Stop => return,
                Action::Disconnect => {
                    // A client restart can change phase without delivering another event.
                    phase = "InProgress";
                    if let Some(mut old) = socket.take() {
                        old.close(None).expect("close old connection");
                    }
                }
                Action::Phase(updated) => {
                    phase = updated;
                    socket
                        .as_mut()
                        .expect("subscribed socket")
                        .send(phase_event(updated))
                        .expect("send gameflow event");
                }
                Action::Raw(text) => {
                    socket
                        .as_mut()
                        .expect("subscribed socket")
                        .send(Message::text(text))
                        .expect("send test event");
                }
            }
        }

        match listener.accept() {
            Ok((mut stream, _)) => {
                stream
                    .set_nonblocking(false)
                    .expect("blocking accepted socket");
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .expect("request timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .expect("response timeout");
                let headers = peek_headers(&stream);
                assert!(
                    headers
                        .to_ascii_lowercase()
                        .contains("authorization: basic cmlvddp0zxn0lxnly3jlda=="),
                    "LCU credentials missing"
                );
                if headers.starts_with("GET / HTTP/1.1") {
                    counts.lock().expect("counts lock").connections += 1;
                    let mut upgraded =
                        tungstenite::accept_hdr(stream, WampHandshake).expect("WebSocket upgrade");
                    upgraded
                        .get_mut()
                        .set_read_timeout(Some(Duration::from_millis(20)))
                        .expect("event timeout");
                    upgraded
                        .send(Message::text(r#"[0,"test-session",1,"fake-lcu"]"#))
                        .expect("WAMP welcome");
                    socket = Some(upgraded);
                } else {
                    // An HTTP response must only be requested after the subscription was received.
                    read_subscription(
                        socket
                            .as_mut()
                            .expect("WebSocket connected before snapshot"),
                        &counts,
                    );
                    let mut request = vec![0; headers.len()];
                    stream
                        .read_exact(&mut request)
                        .expect("consume HTTP headers");
                    let body = if headers.starts_with(&format!("GET {PHASE_URI} HTTP/1.1")) {
                        format!("\"{phase}\"")
                    } else if headers.starts_with("GET /lol-summoner/v1/current-summoner HTTP/1.1")
                    {
                        r#"{"puuid":"test-account","gameName":"Test","tagLine":"EUW"}"#.to_owned()
                    } else if headers.starts_with("GET /lol-champ-select/v1/session HTTP/1.1") {
                        r#"{"myTeam":[{"cellId":0,"championId":266}],"theirTeam":[],"actions":[],"bans":{}}"#.to_owned()
                    } else {
                        panic!("unexpected HTTP request: {headers}");
                    };
                    if let Some(updated) = queued {
                        phase = updated;
                        socket
                            .as_mut()
                            .expect("connected socket")
                            .send(phase_event(updated))
                            .expect("queued event");
                    }
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("snapshot response");
                    counts.lock().expect("counts lock").snapshots += 1;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("fake server accept failed: {error}"),
        }

        if let Some(current) = &mut socket {
            match current.read() {
                Ok(Message::Text(text)) => record_subscription(&text, &counts),
                Ok(Message::Close(_)) => {
                    socket = None;
                    counts.lock().expect("counts lock").disconnected += 1;
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => {
                    socket = None;
                    counts.lock().expect("counts lock").disconnected += 1;
                }
            }
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn peek_headers(stream: &TcpStream) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut bytes = [0; 4096];
    loop {
        let length = stream.peek(&mut bytes).expect("peek request");
        let headers = String::from_utf8_lossy(&bytes[..length]);
        if headers.ends_with("\r\n\r\n") {
            return headers.into_owned();
        }
        assert!(Instant::now() < deadline, "incomplete request headers");
        thread::sleep(Duration::from_millis(1));
    }
}

fn read_subscription(socket: &mut WebSocket<TcpStream>, counts: &Mutex<Counts>) {
    {
        let counts = counts.lock().expect("counts lock");
        if counts.subscriptions > counts.snapshots {
            return;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => {
                record_subscription(&text, counts);
                return;
            }
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            other => panic!("expected subscription, got {other:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "subscription was not sent before snapshot"
        );
    }
}

fn record_subscription(text: &str, counts: &Mutex<Counts>) {
    let frame: serde_json::Value = serde_json::from_str(text).expect("subscription JSON");
    assert!(matches!(
        frame[1].as_str(),
        Some(
            "OnJsonApiEvent_lol-gameflow_v1_gameflow-phase"
                | "OnJsonApiEvent_lol-summoner_v1_current-summoner"
                | "OnJsonApiEvent_lol-champ-select_v1_session"
        )
    ));
    match frame[0].as_u64() {
        Some(5) => counts.lock().expect("counts lock").subscriptions += 1,
        Some(6) => counts.lock().expect("counts lock").unsubscriptions += 1,
        other => panic!("unexpected subscription message {other:?}"),
    }
}

#[test]
fn extension_subscriptions_share_the_alarm_connection_and_can_be_removed() {
    use alarm_at_game_end::sound::SoundPlaybackSettings;
    use alarm_at_game_end::worker::{MonitorCommand, MonitorEvent, MonitorHandle};
    let server = FakeLeague::start("ChampSelect");
    let monitor = MonitorHandle::spawn(
        GameDetectionConfig {
            league_lockfile_override: Some(server.lockfile.clone()),
            ..Default::default()
        },
        SoundPlaybackSettings::default(),
        Vec::new(),
    );
    monitor.send(MonitorCommand::SetLeagueSubscriptions(vec![
        PHASE_URI.to_owned(),
        "/lol-summoner/v1/current-summoner".to_owned(),
        "/lol-champ-select/v1/session".to_owned(),
    ]));
    let mut identity_received = false;
    let mut selection_received = false;
    wait_until(|| {
        for event in monitor.drain_events() {
            if let MonitorEvent::League(alarm_extension_sdk::Event::League { uri, data, .. }) =
                event
            {
                if uri == "/lol-summoner/v1/current-summoner" {
                    identity_received = data["gameName"] == "Test";
                }
                if uri == "/lol-champ-select/v1/session" {
                    selection_received = data["myTeam"][0]["championId"] == 266;
                }
            }
        }
        identity_received && selection_received
    });
    {
        let counts = server.counts.lock().expect("counts lock");
        assert_eq!(
            counts.connections, 1,
            "extensions must reuse the existing socket"
        );
        assert_eq!(
            counts.snapshots, 3,
            "one startup snapshot for each subscribed endpoint"
        );
    }
    monitor.send(MonitorCommand::SetLeagueSubscriptions(Vec::new()));
    wait_until(|| server.counts.lock().expect("counts lock").unsubscriptions == 2);
    server.send(Action::Phase("InProgress"));
    wait_until(|| {
        monitor.drain_events().iter().any(|event| matches!(event, MonitorEvent::Snapshot(snapshot) if snapshot.game_status.activity() == GameActivity::Active))
    });
    assert_eq!(server.counts.lock().expect("counts lock").connections, 1);
}

fn phase_event(phase: &str) -> Message {
    Message::text(
        serde_json::json!([8, TOPIC, {"uri": PHASE_URI, "eventType": "Update", "data": phase}])
            .to_string(),
    )
}

#[test]
fn first_status_includes_an_already_running_game() {
    let server = FakeLeague::start("InProgress");
    let mut detector = server.detector();
    assert!(
        detector.status().is_active(),
        "startup must not release due alarms while the initial state is loading"
    );
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for expected behavior"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn snapshot_detects_an_existing_game_and_events_release_a_waiting_alarm_without_polling() {
    let server = FakeLeague::start("InProgress");
    let mut detector = server.detector();
    wait_until(|| detector.status().is_active());
    let now = Local::now();
    let mut alarms = AlarmEngine::default();
    alarms.schedule(Alarm::new(
        "Laundry",
        now - ChronoDuration::seconds(1),
        true,
    ));
    assert!(alarms.tick(now, detector.status().activity()).is_empty());

    server.send(Action::Phase("EndOfGame"));
    wait_until(|| detector.status().activity() == GameActivity::Inactive);
    let fired = alarms.tick(now, detector.status().activity());
    assert_eq!(fired.len(), 1, "game-end event releases the waiting alarm");
    assert_eq!(fired[0].label, "Laundry");

    // Cover more than the old 750 ms polling interval while callers repeatedly read status.
    let idle_until = Instant::now() + Duration::from_millis(1100);
    while Instant::now() < idle_until {
        assert_eq!(detector.status().activity(), GameActivity::Inactive);
        thread::sleep(Duration::from_millis(10));
    }
    let counts = server.counts.lock().expect("counts lock");
    assert_eq!(
        counts.snapshots, 1,
        "cached status must not trigger HTTP requests"
    );
    assert_eq!(counts.subscriptions, 1);
}

#[test]
fn an_event_queued_during_initial_sync_is_applied() {
    let server = FakeLeague::start_with_queued_event("Lobby", Some("InProgress"));
    let mut detector = server.detector();
    wait_until(|| !detector.status().is_unavailable());
    assert!(
        detector.status().is_active(),
        "first published state includes events queued during the snapshot request"
    );
    assert_eq!(server.counts.lock().expect("counts lock").snapshots, 1);
}

#[test]
fn reconnect_rediscovers_the_client_after_its_lockfile_changes() {
    let first = FakeLeague::start("InProgress");
    let second = FakeLeague::start("Lobby");
    let mut detector = first.detector();
    wait_until(|| detector.status().is_active());
    fs::write(
        &first.lockfile,
        fs::read(&second.lockfile).expect("new client credentials"),
    )
    .expect("replace credentials after client restart");
    first.send(Action::Disconnect);
    wait_until(|| detector.status().activity() == GameActivity::Inactive);
    assert_eq!(first.counts.lock().expect("counts lock").snapshots, 1);
    assert_eq!(second.counts.lock().expect("counts lock").snapshots, 1);
}

#[test]
fn disconnect_clears_cached_activity_and_reconnect_fetches_current_state() {
    let server = FakeLeague::start("Lobby");
    let mut detector = server.detector();
    wait_until(|| detector.status().activity() == GameActivity::Inactive);
    server.send(Action::Phase("InProgress"));
    wait_until(|| detector.status().is_active());
    server.send(Action::Disconnect);
    wait_until(|| detector.status().is_unavailable());
    wait_until(|| detector.status().is_active());
    let counts = server.counts.lock().expect("counts lock");
    assert_eq!(
        counts.snapshots, 2,
        "reconnect refreshes state without waiting for another event"
    );
    assert_eq!(counts.subscriptions, 2, "reconnect renews the subscription");
}

#[test]
fn changing_lockfile_replaces_the_subscription_and_ignores_old_events() {
    let first = FakeLeague::start("InProgress");
    let second = FakeLeague::start("Lobby");
    let mut detector = first.detector();
    wait_until(|| detector.status().is_active());
    detector.apply_config(&GameDetectionConfig {
        league_lockfile_override: Some(second.lockfile.clone()),
        ..Default::default()
    });
    wait_until(|| detector.status().activity() == GameActivity::Inactive);
    wait_until(|| first.counts.lock().expect("counts lock").disconnected == 1);
    second.send(Action::Phase("ChampSelect"));
    wait_until(|| detector.status().is_active());
    assert_eq!(first.counts.lock().expect("counts lock").snapshots, 1);
    assert_eq!(second.counts.lock().expect("counts lock").snapshots, 1);
}

#[test]
fn invalid_gameflow_data_invalidates_cached_activity_and_allows_alarm_fallback() {
    let server = FakeLeague::start("InProgress");
    let mut detector = server.detector();
    wait_until(|| detector.status().is_active());
    server.send(Action::Raw(r#"[8,"OnJsonApiEvent_lol-gameflow_v1_gameflow-phase",{"uri":"/lol-gameflow/v1/gameflow-phase","eventType":"Update","data":null}]"#));
    wait_until(|| detector.status().is_unavailable());
    let now = Local::now();
    let mut alarms = AlarmEngine::default();
    alarms.schedule(Alarm::new("Fallback", now, true));
    assert_eq!(alarms.tick(now, detector.status().activity()).len(), 1);
}

#[test]
fn dropping_detector_closes_an_idle_subscription() {
    let server = FakeLeague::start("InProgress");
    let mut detector = server.detector();
    wait_until(|| detector.status().is_active());
    drop(detector);
    wait_until(|| server.counts.lock().expect("counts lock").disconnected == 1);
}
