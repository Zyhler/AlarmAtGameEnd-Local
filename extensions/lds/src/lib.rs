//! Downloadable LDS integration; all LDS-specific behavior remains outside the alarm executable.

mod delivery;
mod player_identity;
mod revealed;

use alarm_extension_sdk::{Control, Event, HttpRequest, Input, Output};
use delivery::{Completion, Delivery, Destination, Eligibility, Operation, Response, Sharing};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PHASE: &str = "/lol-gameflow/v1/gameflow-phase";
const IDENTITY: &str = "/lol-summoner/v1/current-summoner";
const SELECT: &str = "/lol-champ-select/v1/session";
const GAME: &str = "/lol-gameflow/v1/session";

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    server_url: String,
    token: Option<String>,
    source_id: String,
    team_name: String,
    identity: Option<Value>,
    confirmed_puuid: String,
    sharing: bool,
    account_paused: bool,
    session_counter: u64,
    session_id: String,
    game_id: u64,
    phase: String,
    message: String,
    last_selection: Option<Value>,
    // Keep the installed extension's opaque saved state compatible across this internal refactor.
    #[serde(flatten)]
    delivery: Delivery,
}

impl State {
    fn begin_draft(&mut self, now: u64, game_id: Option<u64>) {
        self.session_counter += 1;
        self.session_id = match game_id {
            Some(id) => format!("{}-game-{id}", self.source_id),
            None => format!("{}-{}-{now}", self.source_id, self.session_counter),
        };
        self.delivery.begin_session();
        self.last_selection = None;
        self.game_id = 0;
    }

    fn reveal(&mut self, game_id: u64, ours: Value, theirs: Value, now: u64) {
        let cancelled = self
            .delivery
            .latest()
            .is_some_and(|draft| draft["status"] == "cancelled");
        if self.session_id.is_empty() || cancelled || (self.game_id != 0 && self.game_id != game_id)
        {
            self.begin_draft(now, Some(game_id));
        }
        self.game_id = game_id;
        let selected = revealed::selection(ours, theirs, self.current_draft());
        if self.last_selection.as_ref() != Some(&selected) {
            self.last_selection = Some(selected);
            queue(self, "completed", now);
        }
    }

    fn current_draft(&self) -> Option<&Value> {
        // After a restart only the last delivery may still describe this champion select.
        self.last_selection.as_ref().or_else(|| {
            self.delivery.latest().filter(|snapshot| {
                snapshot["sessionId"] == self.session_id
                    && snapshot["identity"]["puuid"] == self.confirmed_puuid
            })
        })
    }
}

fn update_identity(state: &mut State, data: &Value) {
    let Some(puuid) = data
        .get("puuid")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    let game_name = data.get("gameName").and_then(Value::as_str).unwrap_or("");
    let tag_line = data.get("tagLine").and_then(Value::as_str).unwrap_or("");
    if game_name.is_empty() || tag_line.is_empty() {
        return;
    }
    state.identity = Some(json!({"puuid": puuid, "gameName": game_name, "tagLine": tag_line}));
    state.account_paused = state.token.is_some() && state.confirmed_puuid != puuid;
    if state.account_paused {
        state.delivery.discard_snapshots();
        state.last_selection = None;
        state.message = "Riot account changed. Confirm this account to resume sharing.".to_owned();
    }
}

fn team(data: &Value, key: &str, allied_bans: &[u64]) -> Vec<Value> {
    data.get(key).and_then(Value::as_array).into_iter().flatten().map(|player| {
        let cell = player["cellId"].as_u64();
        let mut locked = false;
        let mut ban = None;
        for action in data["actions"].as_array().into_iter().flatten()
            .filter_map(Value::as_array).flatten()
            .filter(|action| action["completed"] == true && cell.is_some() && action["actorCellId"].as_u64() == cell)
        {
            match action["type"].as_str() {
                Some("pick") => locked = true,
                Some("ban") => ban = action["championId"].as_u64().filter(|id| allied_bans.contains(id)),
                _ => {}
            }
        }
        let mut pick = json!({"cellId": cell.unwrap_or(0), "championId": player.get("championId").and_then(Value::as_u64).unwrap_or(0),
            "hoverId": player.get("championPickIntent").and_then(Value::as_u64).unwrap_or(0), "locked": locked,
            "position": player.get("assignedPosition").and_then(Value::as_str).unwrap_or("")});
        if key == "myTeam" {
            player_identity::attach(&mut pick, player);
            if let Some(id) = ban {
                pick["banChampionId"] = json!(id);
            }
        }
        pick
    }).collect()
}

fn selected_bans(data: &Value, key: &str) -> Vec<u64> {
    data.get("bans")
        .and_then(|bans| bans.get(key))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .filter(|id| *id > 0)
        .collect()
}

fn queue(state: &mut State, status: &str, now: u64) {
    if !state.sharing || state.account_paused || state.token.is_none() {
        return;
    }
    let Some(identity) = state.identity.clone().or_else(|| {
        state
            .delivery
            .latest()
            .and_then(|snapshot| snapshot.get("identity"))
            .cloned()
    }) else {
        return;
    };
    let mut snapshot = state
        .current_draft()
        .cloned()
        .unwrap_or_else(|| json!({"ourTeam": [], "theirTeam": [], "ourBans": [], "theirBans": []}));
    snapshot["identity"] = identity;
    snapshot["sessionId"] = json!(state.session_id);
    snapshot["status"] = json!(status);
    state.delivery.queue(snapshot, now);
}

/// Advances the LDS sender using host events; no networking or filesystem access occurs here.
pub fn handle(input: Input) -> Output {
    let mut state: State = serde_json::from_value(input.state).unwrap_or_default();
    let now = input.now_ms;
    let mut requests = Vec::new();
    match input.event {
        Event::Start => {
            state.delivery.restart();
            state.identity = None;
            state.last_selection = None;
            state.message = "Waiting for League client".to_owned();
        }
        Event::Action { id, fields } => {
            if let Some(url) = fields.get("server_url") {
                if state.server_url != *url && (state.token.is_some() || !state.delivery.is_idle())
                {
                    state.message = if state.token.is_some() {
                        "Unpair before changing the LDS server."
                    } else {
                        "Wait for pairing to finish before changing the LDS server."
                    }
                    .to_owned();
                } else {
                    state.server_url = url.trim().trim_end_matches('/').to_owned();
                }
            }
            match id.as_str() {
                "pair" if state.token.is_none() && state.delivery.is_idle() => {
                    if let Some(identity) = &state.identity {
                        let body =
                            json!({"code": fields.get("pairing_code"), "identity": identity});
                        requests.extend(state.delivery.request(
                            Operation::Pair,
                            body,
                            Destination {
                                server_url: &state.server_url,
                                token: state.token.as_deref(),
                            },
                        ));
                        state.message = "Pairing with LDS…".to_owned();
                    } else {
                        state.message = "Open League and sign in before pairing.".to_owned();
                    }
                }
                "toggle" => {
                    if state.sharing && state.phase == "ChampSelect" {
                        queue(&mut state, "paused", now);
                    }
                    state.sharing = !state.sharing;
                    state.message = if state.sharing {
                        "Sharing enabled"
                    } else {
                        "Sharing stopped"
                    }
                    .to_owned();
                    if state.sharing && state.phase == "ChampSelect" {
                        queue(&mut state, "live", now);
                    }
                }
                "retry" => {
                    state.delivery.retry(now);
                }
                "confirm" if state.delivery.is_idle() && state.identity.is_some() => {
                    let body = json!({"identity": state.identity});
                    requests.extend(state.delivery.request(
                        Operation::Identity,
                        body,
                        Destination {
                            server_url: &state.server_url,
                            token: state.token.as_deref(),
                        },
                    ));
                }
                "unpair" => {
                    let can_revoke = state.token.is_some() && state.delivery.is_idle();
                    if can_revoke {
                        requests.extend(state.delivery.request(
                            Operation::Unpair,
                            json!({}),
                            Destination {
                                server_url: &state.server_url,
                                token: state.token.as_deref(),
                            },
                        ));
                    }
                    let message = if can_revoke {
                        "Unpaired locally. Remote revocation was requested; you can also remove the companion in LDS."
                    } else {
                        "Unpaired locally. Remove the companion in LDS to revoke its remote pairing."
                    };
                    state = State {
                        server_url: state.server_url,
                        delivery: state.delivery.into_unpaired(),
                        identity: state.identity,
                        message: message.to_owned(),
                        ..Default::default()
                    };
                }
                _ => {}
            }
        }
        Event::League {
            uri,
            data,
            event_type,
            ..
        } => {
            if uri == IDENTITY {
                if event_type == "Delete" {
                    state.identity = None;
                } else {
                    update_identity(&mut state, &data);
                    if state.phase == "ChampSelect" && state.last_selection.is_some() {
                        queue(&mut state, "live", now);
                    }
                }
            } else if uri == PHASE {
                let phase = data.as_str().unwrap_or("").to_owned();
                if phase == "ChampSelect" && state.phase != "ChampSelect" {
                    state.begin_draft(now, None);
                } else if state.phase == "ChampSelect"
                    && !phase.is_empty()
                    && phase != "ChampSelect"
                {
                    let status =
                        if matches!(phase.as_str(), "GameStart" | "InProgress" | "Reconnect") {
                            "completed"
                        } else {
                            "cancelled"
                        };
                    queue(&mut state, status, now);
                }
                state.phase = phase;
            } else if uri == GAME
                && event_type != "Delete"
                && matches!(
                    state.phase.as_str(),
                    "GameStart" | "InProgress" | "Reconnect"
                )
                && matches!(
                    data["phase"].as_str(),
                    Some("GameStart" | "InProgress" | "Reconnect")
                )
            {
                let puuid = state
                    .identity
                    .as_ref()
                    .and_then(|identity| identity["puuid"].as_str())
                    .unwrap_or("");
                if let Some((game_id, ours, theirs)) = revealed::roster(&data, puuid) {
                    state.reveal(game_id, ours, theirs, now);
                }
            } else if uri == SELECT
                && event_type != "Delete"
                && data.is_object()
                && !matches!(
                    state.phase.as_str(),
                    "GameStart" | "InProgress" | "Reconnect"
                )
            {
                if state.session_id.is_empty() {
                    state.begin_draft(now, None);
                }
                let bans = selected_bans(&data, "myTeamBans");
                let selected = json!({"ourTeam": team(&data, "myTeam", &bans), "theirTeam": team(&data, "theirTeam", &[]),
                    "ourBans": bans, "theirBans": selected_bans(&data, "theirTeamBans")});
                if state.last_selection.as_ref() != Some(&selected) {
                    state.last_selection = Some(selected);
                    queue(&mut state, "live", now);
                }
            }
        }
        Event::LeagueDisconnected => {
            state.identity = None;
            state.message = "League disconnected; last snapshot retained.".to_owned();
        }
        Event::Http {
            id,
            status,
            body,
            error,
        } => {
            let sharing = if state.sharing {
                Sharing::Enabled
            } else {
                Sharing::Stopped
            };
            let Some(completion) = state.delivery.receive(
                Response {
                    id: &id,
                    status,
                    body: &body,
                    error: error.as_deref(),
                },
                sharing,
                now,
            ) else {
                return render(state, requests);
            };
            match completion {
                Completion::Success {
                    operation,
                    requested_puuid,
                } => {
                    match operation {
                        Operation::Pair => {
                            state.token = body["token"].as_str().map(str::to_owned);
                            state.source_id = body["sourceId"].as_str().unwrap_or("").to_owned();
                            state.sharing = true;
                            state.message = "Connected to LDS".to_owned();
                        }
                        Operation::Update => {
                            state.message = if state.sharing {
                                "Sharing with LDS"
                            } else {
                                "Sharing stopped"
                            }
                            .to_owned();
                        }
                        _ => {}
                    }
                    if matches!(operation, Operation::Pair | Operation::Identity) {
                        state.confirmed_puuid = requested_puuid;
                        state.account_paused = state
                            .identity
                            .as_ref()
                            .and_then(|identity| identity["puuid"].as_str())
                            != Some(state.confirmed_puuid.as_str());
                        if state.token.is_some() && state.phase == "ChampSelect" {
                            queue(&mut state, "live", now);
                        } else if state.token.is_some()
                            && matches!(
                                state.phase.as_str(),
                                "GameStart" | "InProgress" | "Reconnect"
                            )
                            && state.last_selection.is_some()
                        {
                            queue(&mut state, "completed", now);
                        }
                    }
                    if let Some(name) = body["teamName"].as_str() {
                        state.team_name = name.to_owned();
                    }
                }
                Completion::Notice(message) => state.message = message,
            }
        }
        Event::Tick => {}
        Event::Uninstall => {
            if state.token.is_some() && state.delivery.is_idle() {
                requests.extend(state.delivery.request(
                    Operation::Unpair,
                    json!({}),
                    Destination {
                        server_url: &state.server_url,
                        token: state.token.as_deref(),
                    },
                ));
            }
            state = State::default();
        }
    }
    let eligibility = if state.identity.is_some() && !state.account_paused {
        Eligibility::Ready
    } else {
        Eligibility::Blocked
    };
    requests.extend(state.delivery.poll(
        now,
        eligibility,
        Destination {
            server_url: &state.server_url,
            token: state.token.as_deref(),
        },
    ));
    render(state, requests)
}

fn render(state: State, requests: Vec<HttpRequest>) -> Output {
    let subscriptions = vec![
        PHASE.to_owned(),
        IDENTITY.to_owned(),
        SELECT.to_owned(),
        GAME.to_owned(),
    ];
    let mut controls = vec![
        Control::Label {
            text: state.message.clone(),
        },
        Control::Input {
            id: "server_url".to_owned(),
            label: "LDS website URL".to_owned(),
            value: state.server_url.clone(),
            secret: false,
            read_only: state.token.is_some() || !state.delivery.is_idle(),
            reset_version: 0,
        },
    ];
    if state.token.is_none() {
        controls.push(Control::Input {
            id: "pairing_code".to_owned(),
            label: "Pairing code from LDS".to_owned(),
            value: String::new(),
            secret: true,
            read_only: false,
            reset_version: 0,
        });
        controls.push(Control::Button {
            id: "pair".to_owned(),
            label: "Pair".to_owned(),
        });
    } else {
        controls.push(Control::Label {
            text: format!("Team: {}", state.team_name),
        });
        controls.push(Control::Button {
            id: "toggle".to_owned(),
            label: if state.sharing {
                "Stop sharing"
            } else {
                "Start sharing"
            }
            .to_owned(),
        });
        controls.push(Control::Button {
            id: "unpair".to_owned(),
            label: "Unpair".to_owned(),
        });
    }
    if let Some(identity) = &state.identity {
        controls.push(Control::Label {
            text: format!(
                "League: {}#{}",
                identity["gameName"].as_str().unwrap_or(""),
                identity["tagLine"].as_str().unwrap_or("")
            ),
        });
    }
    if state.account_paused {
        controls.push(Control::Button {
            id: "confirm".to_owned(),
            label: "Confirm this Riot account".to_owned(),
        });
    }
    if state.delivery.is_paused() {
        controls.push(Control::Button {
            id: "retry".to_owned(),
            label: "Retry".to_owned(),
        });
    }
    Output {
        state: serde_json::to_value(state).expect("serializable extension state"),
        controls,
        subscriptions,
        requests,
    }
}

#[cfg(target_arch = "wasm32")]
mod abi {
    /// Allocates a guest-owned input buffer of the requested length.
    #[unsafe(no_mangle)]
    pub extern "C" fn allocate(length: u32) -> u32 {
        Box::into_raw(vec![0_u8; length as usize].into_boxed_slice()) as *mut u8 as u32
    }

    /// Releases an allocation returned by this module.
    ///
    /// # Safety
    /// The pointer and length must describe one live allocation returned by this module.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn release(pointer: u32, length: u32) {
        // SAFETY: the host passes the exact allocation returned by allocate/process, once.
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                pointer as *mut u8,
                length as usize,
            )));
        }
    }

    /// Processes JSON input and returns packed output pointer/length (high/low 32 bits).
    ///
    /// # Safety
    /// The input pointer and length must describe a readable, live guest allocation.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn process(pointer: u32, length: u32) -> u64 {
        // SAFETY: the host allocated and populated these bytes before calling process.
        let input = unsafe { std::slice::from_raw_parts(pointer as *const u8, length as usize) };
        let output = serde_json::from_slice(input)
            .map(super::handle)
            .unwrap_or_default();
        let bytes = serde_json::to_vec(&output)
            .expect("serializable extension output")
            .into_boxed_slice();
        let length = bytes.len() as u64;
        let pointer = Box::into_raw(bytes) as *mut u8 as u64;
        (pointer << 32) | length
    }
}
