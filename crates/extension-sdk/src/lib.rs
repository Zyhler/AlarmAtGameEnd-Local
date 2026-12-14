//! Versioned messages exchanged between the alarm host and downloadable extensions.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Initial extension interface version.
pub const API_VERSION: u32 = 1;

/// Package metadata and the read-only capabilities requested during installation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub league_endpoints: Vec<String>,
    pub network_setting: String,
}

/// One portable, installable file containing metadata and a base64-encoded WebAssembly module.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub manifest: Manifest,
    pub wasm_base64: String,
}

/// Host input; state is opaque to the host and persisted separately for each extension.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub now_ms: u64,
    pub state: Value,
    pub event: Event,
}

/// Events contain no League lockfile credentials or arbitrary filesystem access.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Start,
    Uninstall,
    Tick,
    Action {
        id: String,
        fields: BTreeMap<String, String>,
    },
    League {
        uri: String,
        event_type: String,
        data: Value,
        generation: u64,
    },
    LeagueDisconnected,
    Http {
        id: String,
        status: u16,
        body: Value,
        error: Option<String>,
    },
}

/// A small native UI vocabulary that does not require extension code to link to egui.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Control {
    Label {
        text: String,
    },
    Input {
        id: String,
        label: String,
        /// Initial text for editable inputs; accepted display text for read-only inputs.
        value: String,
        /// Password masking and transient storage: the host does not save this form value.
        secret: bool,
        #[serde(default)]
        read_only: bool,
        /// Increment to replace an existing edit with `value`; ordinary updates preserve edits.
        #[serde(default)]
        reset_version: u64,
    },
    Button {
        id: String,
        label: String,
    },
}

/// The host executes bounded HTTPS requests only against the user-configured origin.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HttpRequest {
    pub id: String,
    pub url: String,
    pub token: Option<String>,
    pub body: Value,
}

/// Declarative effects and the next extension state returned by one bounded invocation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Output {
    pub state: Value,
    pub controls: Vec<Control>,
    pub subscriptions: Vec<String>,
    pub requests: Vec<HttpRequest>,
}
