//! Draft delivery owns queued content, request correlation and the bounded retry lifecycle.

use alarm_extension_sdk::HttpRequest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const API: &str = "/api/companion/v1";
const MAX_ATTEMPTS: u32 = 5;
const RETRY_WINDOW_MS: u64 = 60_000;
const HEARTBEAT_MS: u64 = 15_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Delivery {
    network_paused: bool,
    team_id: String,
    sequence: u64,
    latest: Option<Value>,
    pending: Option<Value>,
    in_flight: Option<String>,
    attempts: u32,
    retry_started: Option<u64>,
    next_attempt: u64,
    next_heartbeat: u64,
    request_counter: u64,
    requested_puuid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Pair,
    Identity,
    Update,
    Heartbeat,
    Unpair,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Pair => "pair",
            Self::Identity => "identity",
            Self::Update => "update",
            Self::Heartbeat => "heartbeat",
            Self::Unpair => "unpair",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Pair => "/pairings/redeem",
            Self::Identity => "/identity",
            Self::Update => "/updates",
            Self::Heartbeat => "/heartbeat",
            Self::Unpair => "/unpair",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id.split('-').next()? {
            "pair" => Some(Self::Pair),
            "identity" => Some(Self::Identity),
            "update" => Some(Self::Update),
            "heartbeat" => Some(Self::Heartbeat),
            "unpair" => Some(Self::Unpair),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Destination<'a> {
    pub server_url: &'a str,
    pub token: Option<&'a str>,
}

pub(super) struct Response<'a> {
    pub id: &'a str,
    pub status: u16,
    pub body: &'a Value,
    pub error: Option<&'a str>,
}

pub(super) enum Sharing {
    Enabled,
    Stopped,
}

pub(super) enum Eligibility {
    Ready,
    Blocked,
}

pub(super) enum Completion {
    Success {
        operation: Operation,
        requested_puuid: String,
    },
    Notice(String),
}

impl Delivery {
    pub(super) fn is_idle(&self) -> bool {
        self.in_flight.is_none()
    }

    pub(super) fn is_paused(&self) -> bool {
        self.network_paused
    }

    pub(super) fn latest(&self) -> Option<&Value> {
        self.latest.as_ref()
    }

    pub(super) fn restart(&mut self) {
        self.in_flight = None;
    }

    pub(super) fn begin_session(&mut self) {
        self.latest = None;
    }

    pub(super) fn discard_snapshots(&mut self) {
        self.latest = None;
        self.pending = None;
    }

    pub(super) fn into_unpaired(self) -> Self {
        Self {
            request_counter: self.request_counter,
            ..Self::default()
        }
    }

    pub(super) fn retry(&mut self, now: u64) {
        self.network_paused = false;
        self.attempts = 0;
        self.retry_started = None;
        self.next_attempt = now;
        self.next_heartbeat = now;
    }

    pub(super) fn queue(&mut self, mut snapshot: Value, now: u64) {
        snapshot
            .as_object_mut()
            .expect("snapshot object")
            .remove("sequence");
        let mut previous = self.pending.clone().or_else(|| self.latest.clone());
        if let Some(previous) = &mut previous {
            previous
                .as_object_mut()
                .expect("snapshot object")
                .remove("sequence");
        }
        if previous.as_ref() == Some(&snapshot) {
            return;
        }
        self.sequence += 1;
        snapshot["sequence"] = json!(self.sequence);
        self.latest = Some(snapshot.clone());
        self.pending = Some(snapshot);
        if self.retry_started.is_none() {
            self.next_attempt = now;
        }
    }

    pub(super) fn request(
        &mut self,
        operation: Operation,
        body: Value,
        destination: Destination<'_>,
    ) -> Option<HttpRequest> {
        if !self.is_idle() {
            return None;
        }
        if matches!(operation, Operation::Pair | Operation::Identity) {
            self.requested_puuid = body["identity"]["puuid"].as_str().unwrap_or("").to_owned();
        }
        self.request_counter += 1;
        let id = format!("{}-{}", operation.name(), self.request_counter);
        self.in_flight = Some(id.clone());
        Some(HttpRequest {
            id,
            url: format!(
                "{}{API}{}",
                destination.server_url.trim_end_matches('/'),
                operation.path()
            ),
            token: destination.token.map(str::to_owned),
            body,
        })
    }

    pub(super) fn receive(
        &mut self,
        response: Response<'_>,
        sharing: Sharing,
        now: u64,
    ) -> Option<Completion> {
        if self.in_flight.as_deref() != Some(response.id) {
            return None;
        }
        let operation = Operation::from_id(response.id)?;
        self.in_flight = None;
        let body = response.body;
        if (200..300).contains(&response.status) && response.error.is_none() {
            self.attempts = 0;
            self.retry_started = None;
            // Detect team movement before acknowledging: an update already queued for that team
            // must not be duplicated just because its acknowledgement reports the new team.
            if let Some(team_id) = body["teamId"].as_str() {
                if matches!(sharing, Sharing::Enabled)
                    && !self.team_id.is_empty()
                    && self.team_id != team_id
                {
                    self.republish();
                }
                self.team_id = team_id.to_owned();
            }
            if operation == Operation::Update
                && self
                    .pending
                    .as_ref()
                    .and_then(|snapshot| snapshot["sequence"].as_u64())
                    == body["sequence"].as_u64()
            {
                self.pending = None;
            }
            if operation == Operation::Identity {
                self.network_paused = false;
            }
            self.next_heartbeat = now + HEARTBEAT_MS;
            return Some(Completion::Success {
                operation,
                requested_puuid: self.requested_puuid.clone(),
            });
        }
        let message = if response.status == 409 && body["code"] == "stale_sequence" {
            if let Some(pending) = &mut self.pending {
                self.sequence = self
                    .sequence
                    .max(body["sequence"].as_u64().unwrap_or(0))
                    .saturating_add(1);
                pending["sequence"] = json!(self.sequence);
                self.latest = Some(pending.clone());
            }
            self.failure(now, "Refreshing the source sequence")
        } else if operation == Operation::Pair {
            body["error"]
                .as_str()
                .unwrap_or("Pairing failed; check the server and code.")
                .to_owned()
        } else if matches!(response.status, 0 | 408 | 429 | 500..) {
            self.failure(now, "LDS unavailable; retrying")
        } else {
            self.network_paused = true;
            body["error"]
                .as_str()
                .unwrap_or("Sending paused; check pairing and team access.")
                .to_owned()
        };
        Some(Completion::Notice(message))
    }

    pub(super) fn poll(
        &mut self,
        now: u64,
        eligibility: Eligibility,
        destination: Destination<'_>,
    ) -> Option<HttpRequest> {
        if self.window_expired(now) && self.attempts > 0 {
            self.network_paused = true;
        }
        if matches!(eligibility, Eligibility::Blocked)
            || destination.token.is_none()
            || !self.is_idle()
            || self.network_paused
            || now < self.next_attempt
        {
            return None;
        }
        let (operation, body) = if let Some(pending) = self.pending.clone() {
            (Operation::Update, pending)
        } else if now >= self.next_heartbeat {
            (Operation::Heartbeat, json!({}))
        } else {
            return None;
        };
        let request = self.request(operation, body, destination)?;
        self.attempts += 1;
        self.retry_started.get_or_insert(now);
        Some(request)
    }

    fn window_expired(&self, now: u64) -> bool {
        self.retry_started
            .is_some_and(|start| now.saturating_sub(start) >= RETRY_WINDOW_MS)
    }

    fn failure(&mut self, now: u64, message: &str) -> String {
        if self.attempts >= MAX_ATTEMPTS || self.window_expired(now) {
            self.network_paused = true;
            "Sending paused after bounded retries. Use Retry to resume.".to_owned()
        } else {
            self.next_attempt = now + (2_000_u64 << self.attempts.saturating_sub(1).min(4));
            message.to_owned()
        }
    }

    fn republish(&mut self) {
        if self.pending.is_none()
            && let Some(mut latest) = self.latest.clone()
        {
            self.sequence += 1;
            latest["sequence"] = json!(self.sequence);
            self.latest = Some(latest.clone());
            self.pending = Some(latest);
        }
    }
}
