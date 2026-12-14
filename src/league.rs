//! League client discovery and game activity tracking through LCU events.

use crate::alarm::GameActivity;
use crate::game::{GameDetectionConfig, GameDetector, GameStatus};
use alarm_extension_sdk::Event;
use std::collections::VecDeque;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use thiserror::Error;

mod connection;

use connection::{LeagueConnection, LeagueConnector};

// Retry discovery while the client is closed, and reconnect after a failed subscription.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
// Cover bounded TCP/TLS/WebSocket setup, the initial HTTP request, and queued-event draining.
const INITIAL_STATE_TIMEOUT: Duration = Duration::from_secs(10);
const WINDOWS_RIOT_CLIENT_INSTALLS_FILE: &str =
    r"C:\ProgramData\Riot Games\RiotClientInstalls.json";
pub const GAME_NAME: &str = "League of Legends";

#[derive(Clone, PartialEq)]
pub struct Lockfile {
    pub process_name: String,
    pub pid: u32,
    pub port: u16,
    pub password: String,
    pub protocol: String,
}

impl fmt::Debug for Lockfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Lockfile")
            .field("process_name", &self.process_name)
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("password", &"<redacted>")
            .field("protocol", &self.protocol)
            .finish()
    }
}

#[derive(Debug, Error)]
pub enum LeagueError {
    #[error("could not read League lockfile")]
    Io(#[from] std::io::Error),
    #[error("invalid League lockfile format")]
    InvalidLockfile,
    #[error("invalid League lockfile pid")]
    InvalidPid,
    #[error("invalid League lockfile port")]
    InvalidPort,
    #[error("could not create League HTTP client")]
    Client(#[from] reqwest::Error),
    #[error("League API returned HTTP {0}")]
    HttpStatus(reqwest::StatusCode),
    #[error("could not build League authorization header")]
    InvalidAuthHeader(#[from] reqwest::header::InvalidHeaderValue),
    #[error("unsupported League lockfile protocol")]
    InvalidProtocol,
    #[error("could not create League TLS connector")]
    Tls(#[from] native_tls::Error),
    #[error("League event connection failed")]
    WebSocket(#[source] Box<tungstenite::Error>),
    #[error("League event connection stopped responding")]
    HeartbeatTimeout,
    #[error("invalid League gameflow event")]
    InvalidEvent,
}

impl From<tungstenite::Error> for LeagueError {
    fn from(error: tungstenite::Error) -> Self {
        Self::WebSocket(Box::new(error))
    }
}

/// Tracks League activity using a background LCU gameflow subscription.
#[derive(Debug)]
pub struct LeagueDetector {
    lockfile_override: Option<PathBuf>,
    status: Arc<Mutex<GameStatus>>,
    commands: Sender<LeagueCommand>,
    events: Arc<Mutex<VecDeque<Event>>>,
    worker: JoinHandle<()>,
}

#[derive(Debug)]
enum LeagueCommand {
    Configure(Option<PathBuf>),
    Subscribe(Vec<String>),
}

/// A read-only extension channel into the detector's existing League connection.
#[derive(Clone, Debug)]
pub(crate) struct LeagueEvents {
    commands: Sender<LeagueCommand>,
    events: Arc<Mutex<VecDeque<Event>>>,
}

impl LeagueEvents {
    pub(crate) fn subscribe(&self, endpoints: Vec<String>) {
        let _ = self.commands.send(LeagueCommand::Subscribe(endpoints));
    }
    pub(crate) fn drain(&self) -> Vec<Event> {
        self.events
            .lock()
            .expect("League event lock poisoned")
            .drain(..)
            .collect()
    }
}

impl LeagueDetector {
    /// Starts client discovery and subscribes whenever a local League client is available.
    /// Waits up to ten seconds for the first detection result so a due alarm does not
    /// fire before an already-running game is discovered. Construct this off the UI thread.
    ///
    /// # Errors
    /// Returns an error if networking or the background thread cannot be initialized.
    pub fn new(lockfile_override: Option<PathBuf>) -> Result<Self, LeagueError> {
        let connector = LeagueConnector::new()?;
        let status = Arc::new(Mutex::new(connecting_status()));
        let (commands, receiver) = mpsc::channel();
        let (initialized, ready) = mpsc::channel();
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let worker_events = Arc::clone(&events);
        let worker_status = Arc::clone(&status);
        let worker_path = lockfile_override.clone();
        let worker = thread::Builder::new()
            .name("league-events".to_owned())
            .spawn(move || {
                run_subscription(
                    worker_path,
                    connector,
                    receiver,
                    worker_status,
                    initialized,
                    worker_events,
                )
            })?;
        let _ = ready.recv_timeout(INITIAL_STATE_TIMEOUT);
        Ok(Self {
            lockfile_override,
            status,
            commands,
            events,
            worker,
        })
    }

    pub(crate) fn extension_events(&self) -> LeagueEvents {
        LeagueEvents {
            commands: self.commands.clone(),
            events: Arc::clone(&self.events),
        }
    }
}

fn connecting_status() -> GameStatus {
    GameStatus::unavailable(GAME_NAME, "connecting to League events")
}

impl GameDetector for LeagueDetector {
    fn status(&mut self) -> GameStatus {
        if self.worker.is_finished() {
            return GameStatus::unavailable(GAME_NAME, "League event listener stopped");
        }
        self.status
            .lock()
            .expect("League status lock poisoned")
            .clone()
    }

    fn apply_config(&mut self, config: &GameDetectionConfig) {
        if self.lockfile_override != config.league_lockfile_override {
            self.lockfile_override = config.league_lockfile_override.clone();
            let _ = self
                .commands
                .send(LeagueCommand::Configure(self.lockfile_override.clone()));
        }
    }
}

fn read_lockfile(lockfile_override: Option<&Path>) -> Result<Option<Lockfile>, LeagueError> {
    let path = lockfile_override
        .filter(|path| path.exists())
        .map(Path::to_path_buf)
        .or_else(|| {
            candidate_lockfile_paths()
                .into_iter()
                .find(|path| path.exists())
        });
    let Some(path) = path else {
        return Ok(None);
    };
    parse_lockfile(&fs::read_to_string(path)?).map(Some)
}

fn run_subscription(
    mut lockfile_override: Option<PathBuf>,
    connector: LeagueConnector,
    commands: Receiver<LeagueCommand>,
    status: Arc<Mutex<GameStatus>>,
    initialized: Sender<()>,
    events: Arc<Mutex<VecDeque<Event>>>,
) {
    let mut connection: Option<LeagueConnection> = None;
    let mut retry_at = Instant::now();
    let mut initialized = Some(initialized);
    let mut subscriptions = Vec::new();
    let mut generation = 0;
    loop {
        let command = if connection.is_some() {
            match commands.try_recv() {
                Ok(path) => Some(path),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        } else {
            match commands.recv_timeout(retry_at.saturating_duration_since(Instant::now())) {
                Ok(path) => Some(path),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        if let Some(command) = command {
            match command {
                LeagueCommand::Configure(path) => {
                    lockfile_override = path;
                    connection = None;
                    retry_at = Instant::now();
                    push_event(&events, Event::LeagueDisconnected);
                    *status.lock().expect("League status lock poisoned") = connecting_status();
                }
                LeagueCommand::Subscribe(endpoints) => {
                    subscriptions = endpoints;
                    if let Some(current) = &mut connection
                        && let Err(error) = current.set_subscriptions(&subscriptions)
                    {
                        connection = None;
                        push_event(&events, Event::LeagueDisconnected);
                        *status.lock().expect("League status lock poisoned") =
                            GameStatus::unavailable(GAME_NAME, error.to_string());
                    }
                }
            }
        }

        if let Some(current) = &mut connection {
            for event in current.drain_events(generation) {
                push_event(&events, event);
            }
            match current.receive() {
                Ok(Some(updated)) => {
                    *status.lock().expect("League status lock poisoned") = updated;
                }
                Ok(None) => {}
                Err(error) => {
                    connection = None;
                    *status.lock().expect("League status lock poisoned") =
                        GameStatus::unavailable(GAME_NAME, error.to_string());
                    retry_at = Instant::now() + RECONNECT_DELAY;
                    push_event(&events, Event::LeagueDisconnected);
                }
            }
            if let Some(current) = &mut connection {
                for event in current.drain_events(generation) {
                    push_event(&events, event);
                }
            }
            continue;
        }

        let result = read_lockfile(lockfile_override.as_deref()).and_then(|lockfile| {
            lockfile
                .map(|lockfile| connector.connect(&lockfile))
                .transpose()
        });
        let updated = match result {
            Ok(Some((mut connected, initial))) => {
                generation += 1;
                match connected.set_subscriptions(&subscriptions) {
                    Ok(()) => {
                        for event in connected.drain_events(generation) {
                            push_event(&events, event);
                        }
                        connection = Some(connected);
                        initial
                    }
                    Err(error) => GameStatus::unavailable(GAME_NAME, error.to_string()),
                }
            }
            Ok(None) => GameStatus::inactive(GAME_NAME, Some("client not running".to_owned())),
            Err(error) => GameStatus::unavailable(GAME_NAME, error.to_string()),
        };
        *status.lock().expect("League status lock poisoned") = updated;
        if let Some(initialized) = initialized.take() {
            let _ = initialized.send(());
        }
        retry_at = Instant::now() + RECONNECT_DELAY;
    }
}

fn push_event(events: &Mutex<VecDeque<Event>>, event: Event) {
    let mut events = events.lock().expect("League event lock poisoned");
    // Keep source backpressure independent of alarm timing and bound an inactive consumer.
    if events.len() >= 64 {
        events.pop_front();
    }
    events.push_back(event);
}

pub fn parse_lockfile(contents: &str) -> Result<Lockfile, LeagueError> {
    let parts: Vec<&str> = contents.trim().split(':').collect();
    if parts.len() != 5 {
        return Err(LeagueError::InvalidLockfile);
    }
    if !matches!(parts[4], "https" | "http") {
        return Err(LeagueError::InvalidProtocol);
    }

    Ok(Lockfile {
        process_name: parts[0].to_owned(),
        pid: parts[1].parse().map_err(|_| LeagueError::InvalidPid)?,
        port: parts[2].parse().map_err(|_| LeagueError::InvalidPort)?,
        password: parts[3].to_owned(),
        protocol: parts[4].to_owned(),
    })
}

pub fn classify_gameflow_phase(phase: &str) -> GameActivity {
    match phase {
        "ReadyCheck" | "ChampSelect" | "GameStart" | "InProgress" | "Reconnect" => {
            GameActivity::Active
        }
        _ => GameActivity::Inactive,
    }
}

fn status_from_gameflow_phase(phase: String) -> GameStatus {
    match classify_gameflow_phase(&phase) {
        GameActivity::Active => GameStatus::active(GAME_NAME, Some(phase)),
        GameActivity::Inactive | GameActivity::Unavailable => {
            GameStatus::inactive(GAME_NAME, Some(format!("client open, phase {phase}")))
        }
    }
}

pub fn candidate_lockfile_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();

    if let Ok(path) = env::var("LEAGUE_LOCKFILE") {
        push_candidate_path(&mut paths, PathBuf::from(path));
    }

    if cfg!(target_os = "windows") {
        push_candidate_path(
            &mut paths,
            Path::new(r"C:\")
                .join("Riot Games")
                .join("League of Legends")
                .join("lockfile"),
        );
        push_windows_candidate(&mut paths, "ProgramFiles");
        push_windows_candidate(&mut paths, "ProgramFiles(x86)");

        if let Ok(system_drive) = env::var("SystemDrive") {
            push_candidate_path(
                &mut paths,
                Path::new(&system_drive)
                    .join("Riot Games")
                    .join("League of Legends")
                    .join("lockfile"),
            );
        }

        for path in windows_riot_client_install_lockfile_paths() {
            push_candidate_path(&mut paths, path);
        }
    } else if cfg!(target_os = "macos") {
        push_candidate_path(
            &mut paths,
            PathBuf::from("/Applications/League of Legends.app/Contents/LoL/lockfile"),
        );
    } else if let Some(home) = dirs_next::home_dir() {
        push_candidate_path(
            &mut paths,
            home.join("Games")
                .join("league-of-legends")
                .join("drive_c")
                .join("Riot Games")
                .join("League of Legends")
                .join("lockfile"),
        );
        push_candidate_path(
            &mut paths,
            home.join(".local")
                .join("share")
                .join("league-of-legends")
                .join("lockfile"),
        );
    }

    paths
}

fn push_windows_candidate(paths: &mut Vec<PathBuf>, env_key: &str) {
    if let Ok(root) = env::var(env_key) {
        push_candidate_path(
            paths,
            Path::new(&root)
                .join("Riot Games")
                .join("League of Legends")
                .join("lockfile"),
        );
    }
}

fn push_candidate_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.as_os_str().is_empty() && !paths.iter().any(|candidate| candidate == &path) {
        paths.push(path);
    }
}

fn windows_riot_client_install_lockfile_paths() -> Vec<PathBuf> {
    let Ok(contents) = fs::read_to_string(WINDOWS_RIOT_CLIENT_INSTALLS_FILE) else {
        return Vec::new();
    };

    riot_client_install_lockfile_paths_from_json(&contents)
}

fn riot_client_install_lockfile_paths_from_json(contents: &str) -> Vec<PathBuf> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(contents) else {
        return Vec::new();
    };

    let Some(associated_clients) = value
        .get("associated_client")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };

    associated_clients
        .keys()
        .map(|install_path| Path::new(install_path).join("lockfile"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockfile_parser_accepts_valid_lcu_shape() {
        let lockfile =
            parse_lockfile("LeagueClient:1234:2999:secret:https").expect("valid lockfile");

        assert_eq!(lockfile.process_name, "LeagueClient");
        assert_eq!(lockfile.pid, 1234);
        assert_eq!(lockfile.port, 2999);
        assert_eq!(lockfile.password, "secret");
        assert_eq!(lockfile.protocol, "https");
    }

    #[test]
    fn lockfile_parser_rejects_missing_fields() {
        assert!(matches!(
            parse_lockfile("LeagueClient:1234:2999"),
            Err(LeagueError::InvalidLockfile)
        ));
    }

    #[test]
    fn active_phases_delay_alarm() {
        for phase in [
            "ReadyCheck",
            "ChampSelect",
            "GameStart",
            "InProgress",
            "Reconnect",
        ] {
            assert_eq!(classify_gameflow_phase(phase), GameActivity::Active);
        }
    }

    #[test]
    fn end_phases_do_not_delay_alarm() {
        for phase in [
            "None",
            "Lobby",
            "Matchmaking",
            "WaitingForStats",
            "PreEndOfGame",
            "EndOfGame",
        ] {
            assert_eq!(classify_gameflow_phase(phase), GameActivity::Inactive);
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn candidate_lockfile_paths_include_default_riot_install() {
        assert!(
            candidate_lockfile_paths()
                .contains(&PathBuf::from(r"C:\Riot Games\League of Legends\lockfile"))
        );
    }

    #[test]
    fn riot_client_installs_json_adds_associated_client_lockfiles() {
        let paths = riot_client_install_lockfile_paths_from_json(
            r#"{
                "associated_client": {
                    "D:/Riot Games/League of Legends/": "D:/Riot Games/Riot Client/RiotClientServices.exe"
                },
                "rc_live": "D:/Riot Games/Riot Client/RiotClientServices.exe"
            }"#,
        );

        assert_eq!(
            paths,
            vec![PathBuf::from("D:/Riot Games/League of Legends/lockfile")]
        );
    }
}
