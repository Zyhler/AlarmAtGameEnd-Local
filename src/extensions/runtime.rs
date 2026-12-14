use alarm_extension_sdk::{API_VERSION, Control, Input, Output, Package};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::collections::BTreeSet;
use wasmi::{Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

const MAX_BYTES: usize = 2 * 1024 * 1024;
// A changing 5v5 draft with LCU summoner metadata and queued state uses ~10.5M fuel.
// Leave headroom for normal payload variations while still stopping runaway guests.
const FUEL_PER_CALL: u64 = 25_000_000;

pub(super) struct Runtime {
    engine: Engine,
    module: Module,
}

impl Runtime {
    pub(super) fn load(package: &Package) -> Result<Self, String> {
        let manifest = &package.manifest;
        if manifest.api_version != API_VERSION {
            return Err("Unsupported extension interface version".to_owned());
        }
        if manifest.id.is_empty()
            || manifest.id.len() > 64
            || manifest.id == "."
            || manifest.id == ".."
            || !manifest
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err("Invalid extension identifier".to_owned());
        }
        if manifest.name.is_empty()
            || manifest.name.len() > 100
            || manifest.version.len() > 40
            || manifest.network_setting.len() > 100
        {
            return Err("Invalid extension metadata".to_owned());
        }
        for uri in &manifest.league_endpoints {
            if !matches!(
                uri.as_str(),
                "/lol-gameflow/v1/gameflow-phase"
                    | "/lol-gameflow/v1/session"
                    | "/lol-champ-select/v1/session"
                    | "/lol-summoner/v1/current-summoner"
            ) {
                return Err("Extension requests an unsupported League capability".to_owned());
            }
        }
        if manifest.league_endpoints.len() > 4 {
            return Err("Too many League capabilities".to_owned());
        }
        let bytes = STANDARD
            .decode(&package.wasm_base64)
            .map_err(|_| "Invalid extension encoding")?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err("Extension module exceeds 8 MiB".to_owned());
        }
        let mut config = wasmi::Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes.as_slice()).map_err(|error| error.to_string())?;
        if module.imports().next().is_some() {
            return Err("This extension interface does not allow system imports".to_owned());
        }
        let runtime = Self { engine, module };
        runtime.call(&Input {
            now_ms: 0,
            state: serde_json::Value::Null,
            event: alarm_extension_sdk::Event::Start,
        })?;
        Ok(runtime)
    }

    pub(super) fn call(&self, input: &Input) -> Result<Output, String> {
        let bytes = serde_json::to_vec(input).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_BYTES {
            return Err("Extension input too large".to_owned());
        }
        let limits = StoreLimitsBuilder::new()
            .memory_size(32 * 1024 * 1024)
            .table_elements(10_000)
            .instances(1)
            .memories(1)
            .tables(2)
            .build();
        let mut store = Store::new(&self.engine, limits);
        store.limiter(|limits| limits);
        store
            .set_fuel(FUEL_PER_CALL)
            .map_err(|error| error.to_string())?;
        let linker = Linker::<StoreLimits>::new(&self.engine);
        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(|error| error.to_string())?;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or("Extension has no memory export")?;
        let allocate = instance
            .get_typed_func::<i32, i32>(&store, "allocate")
            .map_err(|error| error.to_string())?;
        let process = instance
            .get_typed_func::<(i32, i32), i64>(&store, "process")
            .map_err(|error| error.to_string())?;
        let pointer = allocate
            .call(&mut store, bytes.len() as i32)
            .map_err(|error| error.to_string())?;
        memory
            .write(&mut store, pointer as u32 as usize, &bytes)
            .map_err(|error| error.to_string())?;
        let packed = process
            .call(&mut store, (pointer, bytes.len() as i32))
            .map_err(|error| error.to_string())? as u64;
        let length = packed as u32 as usize;
        if length > MAX_BYTES {
            return Err("Extension output too large".to_owned());
        }
        let mut result = vec![0; length];
        memory
            .read(&store, (packed >> 32) as usize, &mut result)
            .map_err(|error| error.to_string())?;
        let output: Output = serde_json::from_slice(&result).map_err(|error| error.to_string())?;
        if output.controls.len() > 32 || output.requests.len() > 1 {
            return Err("Extension exceeded effect limits".to_owned());
        }
        let mut ids = BTreeSet::new();
        for control in &output.controls {
            if let Control::Input { id, .. } | Control::Button { id, .. } = control
                && (id.is_empty() || !ids.insert(id.as_str()))
            {
                return Err("Extension controls require unique non-empty identifiers".to_owned());
            }
            let valid = match control {
                Control::Label { text } => text.len() <= 4096,
                Control::Input {
                    id, label, value, ..
                } => id.len() <= 100 && label.len() <= 200 && value.len() <= 2048,
                Control::Button { id, label } => id.len() <= 100 && label.len() <= 200,
            };
            if !valid {
                return Err("Extension control exceeds size limit".to_owned());
            }
        }
        Ok(output)
    }
}
