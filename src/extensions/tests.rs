use super::*;
use alarm_extension_sdk::{API_VERSION, Manifest};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;

#[test]
#[ignore = "build LDS Wasm first with tools/package-lds-extension.ps1"]
fn compiled_extension_handles_changing_drafts_while_delivery_is_pending() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let package = Package {
        manifest: serde_json::from_slice(
            &fs::read(root.join("extensions/lds/manifest.json")).expect("extension manifest"),
        )
        .expect("manifest JSON"),
        wasm_base64: STANDARD.encode(
            fs::read(root.join("target/wasm32-unknown-unknown/release/lds_alarm_extension.wasm"))
                .expect("build LDS Wasm first"),
        ),
    };
    let runtime = Runtime::load(&package).expect("load real downloadable extension");
    let mut state = json!({
        "token":"test-token", "source_id":"source-a", "confirmed_puuid":"account-a",
        "identity":{"puuid":"account-a","gameName":"Test","tagLine":"EUW"},
        "sharing":true, "server_url":"https://example.test", "next_heartbeat":u64::MAX
    });
    let mut run = |stage: &str, event: Event| {
        let output = runtime
            .call(&Input {
                now_ms: 10_000,
                state: state.clone(),
                event,
            })
            .unwrap_or_else(|error| panic!("{stage}: {error}"));
        state = output.state.clone();
        output
    };
    run(
        "enter champion select",
        Event::League {
            uri: "/lol-gameflow/v1/gameflow-phase".into(),
            event_type: "Update".into(),
            generation: 1,
            data: json!("ChampSelect"),
        },
    );
    let players: Vec<Value> = (0..10).map(|cell| json!({
        "cellId":cell, "championId":(if cell == 0 {0} else {[266,64,103,222,412][cell % 5]}),
        "championPickIntent":0, "assignedPosition":(["top","jungle","middle","bottom","utility"][cell % 5]),
        "puuid":format!("test-player-{cell}"), "summonerId":1000+cell,
        "team":if cell < 5 {1} else {2}, "spell1Id":4, "spell2Id":14,
        "nameVisibilityType":"VISIBLE", "selectedSkinId":0, "wardSkinId":-1,
        "summonerInfo":{
            "accountId":1000+cell, "displayName":format!("Player {cell}"),
            "gameName":format!("Player {cell}"), "internalName":format!("player{cell}"),
            "nameChangeFlag":false, "percentCompleteForNextLevel":70,
            "privacy":"PUBLIC", "profileIconId":18, "puuid":format!("test-player-{cell}"),
            "rerollPoints":{"currentPoints":0,"maxRolls":2,"numberOfRolls":0,
                "pointsCostToRoll":250,"pointsToReroll":250},
            "summonerId":1000+cell, "summonerLevel":30, "tagLine":"TEST",
            "unnamed":false, "xpSinceLastLevel":1954, "xpUntilNextLevel":2784
        }
    })).collect();
    let actions: Vec<Value> = (0..20)
        .map(|id| {
            json!([{
                "id":id, "actorCellId":id % 10, "type":if id < 10 {"ban"} else {"pick"},
                "championId":1, "completed":id != 10, "isInProgress":id == 10
            }])
        })
        .collect();
    let selection = json!({
        "myTeam":&players[..5], "theirTeam":&players[5..], "actions":actions,
        "bans":{"myTeamBans":[1,2,3,4,5],"theirTeamBans":[6,7,8,9,10]},
        "timer":{"phase":"BAN_PICK","adjustedTimeLeftInPhase":5000}
    });
    let draft = run(
        "full champion select",
        Event::League {
            uri: "/lol-champ-select/v1/session".into(),
            event_type: "Update".into(),
            generation: 1,
            data: selection.clone(),
        },
    );
    assert_eq!(draft.requests.len(), 1, "send a full draft to LDS");
    assert_eq!(
        draft.requests[0].body["ourTeam"].as_array().unwrap().len(),
        5
    );
    assert_eq!(draft.requests[0].body["theirTeam"][4]["championId"], 412);
    for hover in 90..110 {
        let mut changed = selection.clone();
        changed["myTeam"][0]["championPickIntent"] = json!(hover);
        let queued = run(
            "hover changes while the previous update is in flight",
            Event::League {
                uri: "/lol-champ-select/v1/session".into(),
                event_type: "Update".into(),
                generation: 1,
                data: changed,
            },
        );
        assert!(
            queued.requests.is_empty(),
            "only one update may be in flight"
        );
    }
    run("tick with the newest draft queued", Event::Tick);
    let delivery = run(
        "deliver the newest hover after acknowledgement",
        Event::Http {
            id: draft.requests[0].id.clone(),
            status: 200,
            error: None,
            body: json!({"sequence":draft.requests[0].body["sequence"]}),
        },
    );
    assert_eq!(delivery.requests.len(), 1);
    assert_eq!(delivery.requests[0].body["ourTeam"][0]["hoverId"], 109);
    assert_eq!(delivery.requests[0].body["theirTeam"][4]["championId"], 412);
}

fn package(wat: &str) -> Package {
    Package {
        manifest: Manifest {
            id: "test".to_owned(),
            name: "Test extension".to_owned(),
            version: "1".to_owned(),
            api_version: API_VERSION,
            league_endpoints: Vec::new(),
            network_setting: "server_url".to_owned(),
        },
        wasm_base64: STANDARD.encode(wat::parse_str(wat).expect("valid test module")),
    }
}

#[test]
fn match_roster_capability_is_available_without_allowing_other_league_endpoints() {
    let output = json!({"state":null,"controls":[],"subscriptions":[],"requests":[]}).to_string();
    let escaped: String = output.bytes().map(|byte| format!("\\{byte:02x}")).collect();
    let mut addon = package(&format!(
        r#"(module (memory (export "memory") 1)
      (data (i32.const 4096) "{escaped}")
      (func (export "allocate") (param i32) (result i32) (i32.const 0))
      (func (export "process") (param i32 i32) (result i64) (i64.const {})))"#,
        (4096_u64 << 32) | output.len() as u64
    ));
    addon.manifest.league_endpoints = vec![
        "/lol-gameflow/v1/gameflow-phase".into(),
        "/lol-summoner/v1/current-summoner".into(),
        "/lol-champ-select/v1/session".into(),
        "/lol-gameflow/v1/session".into(),
    ];
    assert!(
        Runtime::load(&addon).is_ok(),
        "the four read-only draft capabilities must be usable together"
    );
    addon.manifest.league_endpoints = vec!["/lol-login/v1/session".into()];
    assert!(Runtime::load(&addon).is_err());
}

#[test]
fn untrusted_module_cannot_import_system_functions_or_run_forever() {
    let imported = package(r#"(module (import "wasi_snapshot_preview1" "fd_write" (func)))"#);
    assert!(
        Runtime::load(&imported)
            .err()
            .expect("import rejected")
            .contains("system imports")
    );
    let looping = package(
        r#"(module (memory (export "memory") 1)
      (func (export "allocate") (param i32) (result i32) (i32.const 0))
      (func (export "process") (param i32 i32) (result i64) (loop $forever (br $forever)) (i64.const 0)))"#,
    );
    assert!(
        Runtime::load(&looping)
            .err()
            .expect("non-returning extension must be stopped")
            .contains("fuel"),
        "fuel limits must stop a non-returning addon"
    );
    let oversized_table = package(
        r#"(module (memory (export "memory") 1) (table 10001 funcref)
      (func (export "allocate") (param i32) (result i32) (i32.const 0))
      (func (export "process") (param i32 i32) (result i64) (i64.const 0)))"#,
    );
    assert!(
        Runtime::load(&oversized_table)
            .err()
            .expect("oversized table rejected")
            .contains("table"),
        "table allocations must also be bounded"
    );
}

#[test]
fn module_cannot_read_outside_guest_memory_or_choose_a_filesystem_path() {
    let invalid_pointer = package(
        r#"(module (memory (export "memory") 1)
      (func (export "allocate") (param i32) (result i32) (i32.const 0))
      (func (export "process") (param i32 i32) (result i64) (i64.const -4294967292)))"#,
    );
    assert!(Runtime::load(&invalid_pointer).is_err());
    let mut traversal = invalid_pointer;
    traversal.manifest.id = "../outside".to_owned();
    assert!(
        Runtime::load(&traversal)
            .err()
            .expect("path rejected")
            .contains("identifier")
    );
    traversal.manifest.id = "test".to_owned();
    traversal.manifest.api_version = 999;
    assert!(
        Runtime::load(&traversal)
            .err()
            .expect("version rejected")
            .contains("version")
    );
}

#[test]
fn network_effects_cannot_target_another_origin_or_remote_plain_http() {
    for (origin, destination) in [
        ("https://example.test", "https://other.test"),
        ("http://example.test", "http://example.test"),
    ] {
        let result = execute_http(
            origin,
            HttpRequest {
                id: "test".to_owned(),
                url: destination.to_owned(),
                token: None,
                body: json!({}),
            },
        );
        assert!(matches!(
            result,
            Event::Http {
                status: 0,
                error: Some(_),
                ..
            }
        ));
    }
}

#[cfg(windows)]
#[test]
fn saved_extension_credentials_round_trip_through_windows_protection() {
    let original = br#"{"token":"private-companion-credential"}"#;
    let protected = secrets::protect(original).expect("protect extension state");
    assert_ne!(protected, original);
    assert_eq!(
        secrets::unprotect(&protected).expect("unprotect extension state"),
        original
    );
    assert!(secrets::unprotect(b"corrupt saved state").is_err());
}

#[cfg(windows)]
#[test]
fn installing_updating_disabling_and_removing_an_extension_preserves_the_alarm_host() {
    let output = json!({"state": {"token": "protected-companion-token"}, "controls": [
        {"kind": "input", "id": "server_url", "label": "Server", "value": "", "secret": false},
        {"kind": "input", "id": "code", "label": "Code", "value": "", "secret": true}
    ], "subscriptions": ["/lol-champ-select/v1/session"], "requests": []})
    .to_string();
    let escaped: String = output.bytes().map(|byte| format!("\\{byte:02x}")).collect();
    let mut addon = package(&format!(
        r#"(module (memory (export "memory") 1)
      (data (i32.const 4096) "{escaped}")
      (func (export "allocate") (param i32) (result i32) (i32.const 0))
      (func (export "process") (param i32 i32) (result i64) (i64.const {})))"#,
        (4096_u64 << 32) | output.len() as u64
    ));
    addon.manifest.league_endpoints = vec!["/lol-champ-select/v1/session".to_owned()];
    let directory =
        std::env::temp_dir().join(format!("alarm-extension-test-{}", rand::random::<u64>()));
    fs::create_dir(&directory).expect("create extension test directory");
    let source = directory.join("download.json");
    fs::write(&source, serde_json::to_vec(&addon).expect("package JSON"))
        .expect("write downloaded package");
    let host = Extensions::new(directory.clone());
    let wait = |condition: &dyn Fn(&Shared) -> bool| {
        for _ in 0..500 {
            if condition(&host.shared.lock().expect("host state")) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("extension host did not reach expected lifecycle state");
    };
    host.commands
        .send(Command::Install(source.clone()))
        .expect("install");
    wait(&|shared| shared.panels.len() == 1);
    assert!(
        host.shared
            .lock()
            .expect("host state")
            .subscriptions
            .is_empty(),
        "new installs require explicit enabling"
    );
    host.commands
        .send(Command::Enable("test".to_owned(), true))
        .expect("enable");
    wait(&|shared| shared.subscriptions.len() == 1);
    let fields = Arc::clone(&host.shared.lock().expect("host state").panels[0].fields);
    {
        let mut values = fields.lock().expect("field values");
        *values.editor("server_url").expect("server input").value =
            "https://lds.example.test".to_owned();
        values.edited("server_url");
        *values.editor("code").expect("code input").value = "one-time-secret".to_owned();
        values.edited("code");
    }
    host.commands
        .send(Command::Dispatch(
            "test".to_owned(),
            "server_url".to_owned(),
        ))
        .expect("edit settings");
    let read_saved = || -> Option<Value> {
        let bytes = fs::read(directory.join("test.state")).ok()?;
        serde_json::from_slice(&secrets::unprotect(&bytes).ok()?).ok()
    };
    wait(&|_| {
        read_saved()
            .is_some_and(|saved| saved["fields"]["server_url"] == "https://lds.example.test")
    });
    let persisted = read_saved().expect("saved extension state");
    assert_eq!(persisted["state"]["token"], "protected-companion-token");
    assert!(!persisted.to_string().contains("one-time-secret"));
    assert!(persisted["fields"].get("code").is_none());
    addon.manifest.version = "2".to_owned();
    fs::write(&source, serde_json::to_vec(&addon).expect("package JSON")).expect("write update");
    host.commands
        .send(Command::Install(source.clone()))
        .expect("update");
    wait(&|shared| shared.panels[0].version == "2");
    assert!(host.shared.lock().expect("host state").panels[0].enabled);
    {
        let values = fields.lock().expect("updated fields");
        assert_eq!(values.values()["server_url"], "https://lds.example.test");
        assert_eq!(values.values()["code"], "");
        assert_eq!(values.network_origin(), Some("https://lds.example.test"));
    }
    let installed = fs::read(directory.join("test.alarm-extension")).expect("installed package");
    addon.wasm_base64 = "invalid module".to_owned();
    fs::write(&source, serde_json::to_vec(&addon).expect("package JSON"))
        .expect("write bad update");
    host.commands
        .send(Command::Install(source.clone()))
        .expect("reject bad update");
    wait(&|shared| shared.error.is_some());
    assert_eq!(
        fs::read(directory.join("test.alarm-extension")).expect("preserved package"),
        installed
    );
    host.commands
        .send(Command::Enable("test".to_owned(), false))
        .expect("disable");
    wait(&|shared| !shared.panels[0].enabled && shared.subscriptions.is_empty());
    host.commands
        .send(Command::Enable("test".to_owned(), true))
        .expect("re-enable");
    wait(&|shared| shared.panels[0].enabled && shared.subscriptions.len() == 1);
    assert_eq!(
        fields.lock().expect("re-enabled fields").values()["server_url"],
        "https://lds.example.test"
    );
    host.commands
        .send(Command::Remove("test".to_owned()))
        .expect("remove");
    wait(&|shared| shared.panels.is_empty());
    assert!(!directory.join("test.state").exists());
    assert!(!directory.join("test.alarm-extension").exists());
    drop(host);
    fs::remove_file(source).expect("remove test download");
    fs::remove_dir(directory).expect("remove empty test directory");
}

#[test]
#[ignore = "build LDS Wasm first; requires the sibling LDS-Companion-Server checkout"]
fn compiled_extension_pairs_and_delivers_a_final_snapshot_to_the_real_receiver() {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    struct Harness(Child);
    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = root
        .parent()
        .and_then(Path::parent)
        .expect("repositories parent")
        .join("LDS-Companion-Server/Cargo.toml");
    let build = Command::new("cargo")
        .args(["test", "--manifest-path"])
        .arg(manifest)
        .args([
            "--test",
            "extension_harness",
            "--no-run",
            "--message-format=json",
            "--offline",
        ])
        .output()
        .expect("build Rust receiver test harness");
    assert!(
        build.status.success(),
        "receiver harness build: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let executable = String::from_utf8(build.stdout)
        .expect("Cargo output")
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["target"]["name"] == "extension_harness")
        .find_map(|message| message["executable"].as_str().map(str::to_owned))
        .expect("compiled receiver test executable");
    let mut harness = Harness(
        Command::new(executable)
            .args(["--ignored", "--nocapture"])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start local receiver"),
    );
    let config: Value = BufReader::new(harness.0.stdout.take().expect("receiver output"))
        .lines()
        .map(|line| line.expect("receiver output line"))
        .find_map(|line| {
            serde_json::from_str::<Value>(&line)
                .ok()
                .filter(|value| value["url"].is_string())
        })
        .expect("receiver startup JSON");
    let server = config["url"].as_str().expect("receiver URL");
    let manifest = serde_json::from_slice(
        &fs::read(root.join("extensions/lds/manifest.json")).expect("extension manifest"),
    )
    .expect("manifest JSON");
    let package = Package {
        manifest,
        wasm_base64: STANDARD.encode(
            fs::read(root.join("target/wasm32-unknown-unknown/release/lds_alarm_extension.wasm"))
                .expect("build LDS Wasm first"),
        ),
    };
    let runtime = Runtime::load(&package).expect("load real downloadable extension");
    let mut state = Value::Null;
    let mut run = |event: Event| {
        let mut output = runtime
            .call(&Input {
                now_ms: 10_000,
                state: state.clone(),
                event,
            })
            .expect("run compiled addon");
        state = output.state.clone();
        for _ in 0..4 {
            let Some(request) = output.requests.pop() else {
                break;
            };
            let response = execute_http(server, request);
            if let Event::Http {
                status,
                error,
                body,
                ..
            } = &response
            {
                assert_eq!(
                    *status, 200,
                    "receiver response {body}; transport {error:?}"
                );
            }
            output = runtime
                .call(&Input {
                    now_ms: 10_001,
                    state: state.clone(),
                    event: response,
                })
                .expect("handle receiver response");
            state = output.state.clone();
        }
    };
    run(Event::Start);
    run(Event::League {
        uri: "/lol-summoner/v1/current-summoner".to_owned(),
        event_type: "Update".to_owned(),
        data: json!({"puuid": "account-a", "gameName": "Test", "tagLine": "EUW"}),
        generation: 1,
    });
    run(Event::Action {
        id: "pair".to_owned(),
        fields: BTreeMap::from([
            ("server_url".to_owned(), server.to_owned()),
            (
                "pairing_code".to_owned(),
                config["code"].as_str().expect("pairing code").to_owned(),
            ),
        ]),
    });
    run(Event::League {
        uri: "/lol-gameflow/v1/gameflow-phase".to_owned(),
        event_type: "Update".to_owned(),
        data: json!("ChampSelect"),
        generation: 1,
    });
    run(Event::League {
        uri: "/lol-champ-select/v1/session".to_owned(),
        event_type: "Update".to_owned(),
        generation: 1,
        data: json!({"myTeam": [{"cellId": 0, "championId": 266, "championPickIntent": 0, "assignedPosition": "top", "puuid":"account-a", "summonerInfo":{"gameName":"Test","tagLine":"EUW"}}], "theirTeam": [],
            "bans": {"myTeamBans": [1], "theirTeamBans": []}, "actions": [[
                {"actorCellId": 0, "type": "ban", "completed": true, "championId": 1},
                {"actorCellId": 0, "type": "pick", "completed": true}]]}),
    });
    run(Event::League {
        uri: "/lol-gameflow/v1/gameflow-phase".to_owned(),
        event_type: "Update".to_owned(),
        data: json!("GameStart"),
        generation: 1,
    });
    run(Event::League {
        uri: "/lol-gameflow/v1/session".to_owned(),
        event_type: "Update".to_owned(),
        generation: 1,
        data: json!({"phase":"GameStart","gameData":{"gameId":12345,
            "teamOne":[{"puuid":"account-a","championId":266}],
            "teamTwo":[{"puuid":"enemy-private","championId":103}]}}),
    });
    let result: Value = reqwest::blocking::Client::new()
        .get(format!("{server}/api/companion/v1/sources?teamId=team-a"))
        .bearer_auth("integration-viewer-token-0000000000")
        .send()
        .expect("read team feed")
        .json()
        .expect("feed JSON");
    assert_eq!(result["sources"][0]["snapshot"]["status"], "completed");
    assert_eq!(
        result["sources"][0]["snapshot"]["ourTeam"][0]["banChampionId"],
        1
    );
    assert_eq!(
        result["sources"][0]["snapshot"]["theirTeam"][0]["championId"],
        103
    );
    assert_eq!(
        result["sources"][0]["snapshot"]["ourTeam"][0]["championId"],
        266
    );
    assert_eq!(
        result["sources"][0]["snapshot"]["ourTeam"][0]["identity"],
        json!({"puuid":"account-a","gameName":"Test","tagLine":"EUW"})
    );
    assert!(
        result["sources"][0]["snapshot"]["theirTeam"][0]
            .get("identity")
            .is_none()
    );
}
