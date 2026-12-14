//! Installable WebAssembly extensions with bounded execution and read-only League capabilities.

mod fields;
mod runtime;
mod secrets;

#[cfg(test)]
mod tests;

use alarm_extension_sdk::{Control, Event, HttpRequest, Input, Output, Package};
use eframe::egui;
use fields::{Fields, StoredFields};
use runtime::Runtime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MAX_PACKAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Default)]
struct Panel {
    id: String,
    name: String,
    version: String,
    enabled: bool,
    error: Option<String>,
    controls: Vec<Control>,
    capabilities: Vec<String>,
    fields: Arc<Mutex<Fields>>,
}

enum Command {
    Install(PathBuf),
    Enable(String, bool),
    Remove(String),
    Dispatch(String, String),
    HttpResult(String, u64, Event),
    League(Event),
    Stop,
}

#[derive(Default)]
struct Shared {
    panels: Vec<Panel>,
    subscriptions: Vec<String>,
    error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    enabled: bool,
    state: Value,
    #[serde(flatten)]
    form: StoredFields,
}

struct Extension {
    package: Package,
    runtime: Runtime,
    saved: Saved,
    controls: Vec<Control>,
    error: Option<String>,
    http_pending: bool,
    epoch: u64,
    subscriptions: Vec<String>,
    fields: Arc<Mutex<Fields>>,
}

impl Extension {
    fn new(
        package: Package,
        runtime: Runtime,
        mut saved: Saved,
        previous_fields: Option<Arc<Mutex<Fields>>>,
    ) -> Self {
        let updating = previous_fields.is_some();
        let fields = previous_fields.unwrap_or_else(|| {
            Arc::new(Mutex::new(Fields::restore(
                std::mem::take(&mut saved.form),
                &package.manifest.network_setting,
            )))
        });
        {
            let mut values = fields.lock().expect("extension fields lock poisoned");
            values.configure(&package.manifest.network_setting);
            if updating {
                values.suspend();
            }
        }
        Self {
            package,
            runtime,
            saved,
            controls: Vec::new(),
            error: None,
            http_pending: false,
            epoch: rand::random(),
            subscriptions: Vec::new(),
            fields,
        }
    }
}

pub(crate) struct Extensions {
    commands: Sender<Command>,
    shared: Arc<Mutex<Shared>>,
    last_subscriptions: Vec<String>,
}

impl Extensions {
    pub(crate) fn new(directory: PathBuf) -> Self {
        let (commands, receiver) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let worker_shared = Arc::clone(&shared);
        let replies = commands.clone();
        thread::spawn(move || worker(directory, receiver, replies, worker_shared));
        Self {
            commands,
            shared,
            last_subscriptions: Vec::new(),
        }
    }

    pub(crate) fn league(&self, event: Event) {
        let _ = self.commands.send(Command::League(event));
    }

    pub(crate) fn take_subscriptions(&mut self) -> Option<Vec<String>> {
        let subscriptions = self
            .shared
            .lock()
            .expect("extensions state lock poisoned")
            .subscriptions
            .clone();
        if subscriptions == self.last_subscriptions {
            return None;
        }
        self.last_subscriptions = subscriptions.clone();
        Some(subscriptions)
    }

    pub(crate) fn ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Extensions");
        ui.label("Install optional functionality without opening another application.");
        if ui.button("Install extension from file").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Alarm extension", &["alarm-extension"])
                .pick_file()
        {
            let _ = self.commands.send(Command::Install(path));
        }
        let (panels, error) = {
            let shared = self.shared.lock().expect("extensions state lock poisoned");
            (shared.panels.clone(), shared.error.clone())
        };
        if let Some(error) = error {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
        }
        if panels.is_empty() {
            ui.label("No extensions installed. Alarms work independently.");
        }
        for panel in panels {
            ui.separator();
            ui.heading(format!("{} {}", panel.name, panel.version));
            ui.label(format!("Read-only League access: {}. Network access is restricted to the server URL you enter.", panel.capabilities.join(", ")));
            ui.horizontal(|ui| {
                if ui
                    .button(if panel.enabled { "Disable" } else { "Enable" })
                    .clicked()
                {
                    let _ = self
                        .commands
                        .send(Command::Enable(panel.id.clone(), !panel.enabled));
                }
                if ui
                    .button("Remove extension and its saved pairing")
                    .clicked()
                {
                    let _ = self.commands.send(Command::Remove(panel.id.clone()));
                }
            });
            if let Some(error) = panel.error {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
            if !panel.enabled {
                continue;
            }
            let mut fields = panel.fields.lock().expect("extension fields lock poisoned");
            if let Some(origin) = fields.network_origin() {
                ui.label(format!("Allowed server: {origin}"));
            } else {
                ui.label("Enter a server URL to allow network requests.");
            }
            for control in panel.controls {
                match control {
                    Control::Label { text } => {
                        ui.label(text);
                    }
                    Control::Input { id, label, .. } => {
                        let Some(editor) = fields.editor(&id) else {
                            continue;
                        };
                        let changed = ui
                            .horizontal(|ui| {
                                ui.label(label);
                                ui.add(
                                    egui::TextEdit::singleline(editor.value)
                                        .password(editor.secret)
                                        .interactive(!editor.read_only)
                                        .char_limit(2048)
                                        .id_salt((&panel.id, &id)),
                                )
                                .changed()
                            })
                            .inner;
                        if changed {
                            fields.edited(&id);
                            let _ = self.commands.send(Command::Dispatch(panel.id.clone(), id));
                        }
                    }
                    Control::Button { id, label } => {
                        if ui.button(label).clicked() {
                            let _ = self.commands.send(Command::Dispatch(panel.id.clone(), id));
                        }
                    }
                }
            }
        }
    }
}

impl Drop for Extensions {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn read_package(path: &Path) -> Result<Package, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|error| error.to_string())?
        .take(MAX_PACKAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_PACKAGE_BYTES {
        return Err("Package exceeds 16 MiB".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn save(directory: &Path, id: &str, extension: &mut Extension) -> Result<(), String> {
    extension.saved.form = extension
        .fields
        .lock()
        .expect("extension fields lock poisoned")
        .snapshot();
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let encoded = serde_json::to_vec(&extension.saved).map_err(|error| error.to_string())?;
    let protected = secrets::protect(&encoded).map_err(|error| error.to_string())?;
    let path = directory.join(format!("{id}.state"));
    let temporary = directory.join(format!("{id}.state.tmp"));
    fs::write(&temporary, protected).map_err(|error| error.to_string())?;
    fs::rename(temporary, path).map_err(|error| error.to_string())
}

fn publish(extensions: &BTreeMap<String, Extension>, shared: &Mutex<Shared>) {
    let mut snapshot = shared.lock().expect("extensions state lock poisoned");
    snapshot.panels = extensions
        .iter()
        .map(|(id, extension)| Panel {
            id: id.clone(),
            name: extension.package.manifest.name.clone(),
            version: extension.package.manifest.version.clone(),
            enabled: extension.saved.enabled,
            error: extension.error.clone(),
            controls: extension.controls.clone(),
            capabilities: extension.package.manifest.league_endpoints.clone(),
            fields: Arc::clone(&extension.fields),
        })
        .collect();
    snapshot.subscriptions = extensions
        .values()
        .filter(|extension| extension.saved.enabled && extension.error.is_none())
        .flat_map(|extension| extension.subscriptions.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
}

fn dispatch(
    directory: &Path,
    id: &str,
    extension: &mut Extension,
    event: Event,
    replies: &Sender<Command>,
) {
    if !extension.saved.enabled || extension.error.is_some() {
        return;
    }
    if matches!(event, Event::Http { .. }) {
        extension.http_pending = false;
    }
    let result = extension.runtime.call(&Input {
        now_ms: now_ms(),
        state: extension.saved.state.clone(),
        event,
    });
    match result {
        Ok(Output {
            state,
            controls,
            subscriptions,
            requests,
        }) => {
            if subscriptions
                .iter()
                .any(|uri| !extension.package.manifest.league_endpoints.contains(uri))
            {
                extension.error = Some("Extension requested an undeclared capability".to_owned());
                return;
            }
            extension.saved.state = state;
            extension.subscriptions = subscriptions;
            extension
                .fields
                .lock()
                .expect("extension fields lock poisoned")
                .reconcile(&controls);
            extension.controls = controls;
            if let Err(error) = save(directory, id, extension) {
                extension.error = Some(format!(
                    "Extension stopped because its state could not be saved: {error}"
                ));
                return;
            }
            for request in requests {
                if extension.http_pending {
                    extension.error =
                        Some("Extension exceeded concurrent request limit".to_owned());
                    break;
                }
                extension.http_pending = true;
                let origin = extension
                    .fields
                    .lock()
                    .expect("extension fields lock poisoned")
                    .network_origin()
                    .unwrap_or_default()
                    .to_owned();
                let replies = replies.clone();
                let id = id.to_owned();
                let epoch = extension.epoch;
                thread::spawn(move || {
                    let event = execute_http(&origin, request);
                    let _ = replies.send(Command::HttpResult(id, epoch, event));
                });
            }
        }
        Err(error) => extension.error = Some(format!("Extension stopped: {error}")),
    }
}

fn execute_http(origin: &str, request: HttpRequest) -> Event {
    let result = (|| -> Result<(u16, Value), String> {
        let configured = reqwest::Url::parse(origin).map_err(|_| "Enter an absolute server URL")?;
        let url = reqwest::Url::parse(&request.url).map_err(|_| "Invalid extension request URL")?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if url.origin() != configured.origin()
            || (!local && url.scheme() != "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("Extension requests are limited to the configured HTTPS server".to_owned());
        }
        let body = serde_json::to_vec(&request.body).map_err(|_| "Invalid request body")?;
        if body.len() > 64 * 1024 {
            return Err("Extension request too large".to_owned());
        }
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| "Could not initialize extension HTTP")?;
        let mut call = client
            .post(url)
            .header("Content-Type", "application/json")
            .body(body);
        if let Some(token) = request.token {
            call = call.bearer_auth(token);
        }
        let response = call.send().map_err(|_| "Server could not be reached")?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        response
            .take(128 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Could not read server response")?;
        if bytes.len() > 128 * 1024 {
            return Err("Server response too large".to_owned());
        }
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok((status, body))
    })();
    match result {
        Ok((status, body)) => Event::Http {
            id: request.id,
            status,
            body,
            error: None,
        },
        Err(error) => Event::Http {
            id: request.id,
            status: 0,
            body: Value::Null,
            error: Some(error),
        },
    }
}

fn worker(
    directory: PathBuf,
    commands: Receiver<Command>,
    replies: Sender<Command>,
    shared: Arc<Mutex<Shared>>,
) {
    let mut extensions = BTreeMap::new();
    let mut league_cache: BTreeMap<String, Event> = BTreeMap::new();
    if let Ok(files) = fs::read_dir(&directory) {
        for file in files.flatten().take(32) {
            if file
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                != Some("alarm-extension")
            {
                continue;
            }
            match read_package(&file.path())
                .and_then(|package| Runtime::load(&package).map(|runtime| (package, runtime)))
            {
                Ok((package, runtime)) => {
                    let id = package.manifest.id.clone();
                    let saved = match fs::read(directory.join(format!("{id}.state"))) {
                        Ok(bytes) => secrets::unprotect(&bytes)
                            .map_err(|error| error.to_string())
                            .and_then(|bytes| {
                                serde_json::from_slice(&bytes).map_err(|error| error.to_string())
                            }),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            Ok(Saved::default())
                        }
                        Err(error) => Err(error.to_string()),
                    };
                    match saved {
                        Ok(saved) => {
                            let mut extension = Extension::new(package, runtime, saved, None);
                            dispatch(&directory, &id, &mut extension, Event::Start, &replies);
                            extensions.insert(id, extension);
                        }
                        Err(error) => {
                            shared.lock().expect("extensions state lock poisoned").error = Some(
                                format!(
                                    "Saved extension state was preserved because it could not be loaded: {error}"
                                ),
                            )
                        }
                    }
                }
                Err(error) => {
                    shared.lock().expect("extensions state lock poisoned").error = Some(error)
                }
            }
        }
    }
    publish(&extensions, &shared);
    loop {
        match commands.recv_timeout(Duration::from_secs(1)) {
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Ok(Command::Install(path)) => {
                let result = (|| -> Result<(), String> {
                    let package = read_package(&path)?;
                    let runtime = Runtime::load(&package)?;
                    let id = package.manifest.id.clone();
                    if extensions.len() >= 8 && !extensions.contains_key(&id) {
                        return Err("At most eight extensions may be installed".to_owned());
                    }
                    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
                    let temporary = directory.join(format!("{id}.package.tmp"));
                    fs::write(
                        &temporary,
                        serde_json::to_vec(&package).map_err(|error| error.to_string())?,
                    )
                    .map_err(|error| error.to_string())?;
                    fs::rename(temporary, directory.join(format!("{id}.alarm-extension")))
                        .map_err(|error| error.to_string())?;
                    let previous = extensions.remove(&id);
                    let (saved, fields) = previous
                        .map(|extension| (extension.saved, Some(extension.fields)))
                        .unwrap_or_default();
                    let mut extension = Extension::new(package, runtime, saved, fields);
                    dispatch(&directory, &id, &mut extension, Event::Start, &replies);
                    for uri in extension.package.manifest.league_endpoints.clone() {
                        if let Some(event) = league_cache.get(&uri) {
                            dispatch(&directory, &id, &mut extension, event.clone(), &replies);
                        }
                    }
                    extensions.insert(id, extension);
                    Ok(())
                })();
                shared.lock().expect("extensions state lock poisoned").error = result.err();
            }
            Ok(Command::Enable(id, enabled)) => {
                if let Some(extension) = extensions.get_mut(&id) {
                    extension.saved.enabled = enabled;
                    extension.error = None;
                    extension.http_pending = false;
                    extension.epoch = rand::random();
                    if enabled {
                        dispatch(&directory, &id, extension, Event::Start, &replies);
                        for uri in extension.package.manifest.league_endpoints.clone() {
                            if let Some(event) = league_cache.get(&uri) {
                                dispatch(&directory, &id, extension, event.clone(), &replies);
                            }
                        }
                    } else {
                        extension
                            .fields
                            .lock()
                            .expect("extension fields lock poisoned")
                            .suspend();
                        if let Err(error) = save(&directory, &id, extension) {
                            extension.error = Some(error);
                        }
                    }
                }
            }
            Ok(Command::Remove(id)) => {
                if let Some(mut extension) = extensions.remove(&id) {
                    extension.saved.enabled = true;
                    extension.error = None;
                    dispatch(&directory, &id, &mut extension, Event::Uninstall, &replies);
                    for path in [
                        directory.join(format!("{id}.alarm-extension")),
                        directory.join(format!("{id}.state")),
                    ] {
                        if let Err(error) = fs::remove_file(path)
                            && error.kind() != std::io::ErrorKind::NotFound
                        {
                            shared.lock().expect("extensions state lock poisoned").error =
                                Some(error.to_string());
                        }
                    }
                }
            }
            Ok(Command::Dispatch(id, action_id)) => {
                if let Some(extension) = extensions.get_mut(&id) {
                    let fields = extension
                        .fields
                        .lock()
                        .expect("extension fields lock poisoned")
                        .action(&action_id);
                    if let Some(fields) = fields {
                        dispatch(
                            &directory,
                            &id,
                            extension,
                            Event::Action {
                                id: action_id,
                                fields,
                            },
                            &replies,
                        );
                    }
                }
            }
            Ok(Command::HttpResult(id, epoch, event)) => {
                if let Some(extension) = extensions.get_mut(&id)
                    && extension.epoch == epoch
                {
                    dispatch(&directory, &id, extension, event, &replies);
                }
            }
            Ok(Command::League(event)) => {
                match &event {
                    Event::League { uri, .. } => {
                        league_cache.insert(uri.clone(), event.clone());
                    }
                    Event::LeagueDisconnected => league_cache.clear(),
                    _ => {}
                }
                for (id, extension) in &mut extensions {
                    if let Event::League { uri, .. } = &event
                        && !extension.package.manifest.league_endpoints.contains(uri)
                    {
                        continue;
                    }
                    dispatch(&directory, id, extension, event.clone(), &replies);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                for (id, extension) in &mut extensions {
                    dispatch(&directory, id, extension, Event::Tick, &replies);
                }
            }
        }
        publish(&extensions, &shared);
    }
}
