use super::*;
use std::collections::BTreeMap;

fn step(state: &mut Value, now: u64, event: Event) -> Output {
    let output = handle(Input {
        now_ms: now,
        state: state.clone(),
        event,
    });
    *state = output.state.clone();
    output
}

fn league(uri: &str, data: Value) -> Event {
    Event::League {
        uri: uri.to_owned(),
        event_type: "Update".to_owned(),
        data,
        generation: 1,
    }
}

fn paired() -> Value {
    json!({
        "token": "test-token", "source_id": "source-a", "confirmed_puuid": "account-a",
        "identity": {"puuid": "account-a", "gameName": "Test", "tagLine": "EUW"},
        "sharing": true, "server_url": "http://127.0.0.1:8081", "next_heartbeat": u64::MAX
    })
}

fn selection(champion: u64) -> Value {
    json!({"myTeam": [{"cellId": 0, "championId": champion, "championPickIntent": 64, "assignedPosition": "jungle", "puuid": "private-other-player", "summonerName": "Hidden"}],
        "theirTeam": [], "bans": {"myTeamBans": [1], "theirTeamBans": [2]},
        "actions": [[{"actorCellId": 0, "type": "pick", "completed": true}]]})
}

#[test]
fn reports_only_completed_allied_bans_for_the_actor() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let mut data = selection(64);
    data["myTeam"] = json!([{"cellId": 0}, {"cellId": 2}, {"cellId": 3}]);
    data["theirTeam"] = json!([{"cellId": 5}]);
    data["actions"][0] = json!([
        {"actorCellId": 0, "type":"ban", "completed":false, "championId":1},
        {"actorCellId": 2, "type":"ban", "completed":true, "championId":1},
        {"actorCellId": 3, "type":"ban", "completed":true, "championId":-1},
        {"actorCellId": 5, "type":"ban", "completed":true, "championId":2}
    ]);
    let output = step(&mut state, 200, league(SELECT, data));
    let body = &output.requests[0].body;
    assert_eq!(body["ourTeam"][1]["banChampionId"], 1);
    assert!(body["ourTeam"][0].get("banChampionId").is_none());
    assert!(body["ourTeam"][2].get("banChampionId").is_none());
    assert!(body["theirTeam"][0].get("banChampionId").is_none());
}

#[test]
fn hidden_missing_and_oversized_names_do_not_prevent_sharing_visible_picks() {
    for player in [
        json!({"puuid":"ally-account","nameVisibilityType":"HIDDEN","summonerInfo":{"gameName":"Hidden label","tagLine":"EUW"}}),
        json!({"puuid":"ally-account","gameName":"Name without tag"}),
        json!({"puuid":"ally-account","gameName":"x".repeat(101),"tagLine":"EUW"}),
    ] {
        let mut state = paired();
        step(&mut state, 100, league(PHASE, json!("ChampSelect")));
        let mut data = selection(64);
        for (key, value) in player.as_object().unwrap() {
            data["myTeam"][0][key] = value.clone();
        }
        let output = step(&mut state, 200, league(SELECT, data));
        assert_eq!(
            output.requests[0].body["ourTeam"][0]["identity"],
            json!({"puuid":"ally-account"})
        );
        assert_eq!(output.requests[0].body["ourTeam"][0]["championId"], 64);
    }
}

#[test]
fn allied_riot_identities_accompany_picks_without_forwarding_enemy_accounts_or_profile_metadata() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let mut data = selection(64);
    data["myTeam"][0]["puuid"] = json!("ally-account");
    data["myTeam"][0]["summonerInfo"] = json!({
        "gameName":" Teammate ","tagLine":" EUW ","profileIconId":123,
        "chat":"never-share-chat"
    });
    data["theirTeam"] = json!([{"cellId":5,"championId":103,"puuid":"enemy-account",
        "summonerInfo":{"gameName":"Enemy","tagLine":"TEST"}}]);
    let output = step(&mut state, 200, league(SELECT, data));
    let snapshot = &output.requests[0].body;
    assert_eq!(
        snapshot["ourTeam"][0]["identity"],
        json!({"puuid":"ally-account","gameName":"Teammate","tagLine":"EUW"})
    );
    assert!(snapshot["theirTeam"][0].get("identity").is_none());
    let stored = output.state.to_string();
    assert!(!stored.contains("enemy-account"));
    assert!(!stored.contains("profileIconId"));
    assert!(!stored.contains("never-share-chat"));
}

#[test]
fn allied_identities_remain_matchable_when_the_running_roster_omits_visible_names() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let mut data = selection(64);
    data["myTeam"][0]["puuid"] = json!("account-a");
    data["myTeam"][0]["summonerInfo"] = json!({"gameName":"Test","tagLine":"EUW"});
    let initial = step(&mut state, 200, league(SELECT, data));
    step(
        &mut state,
        300,
        Event::Http {
            id: initial.requests[0].id.clone(),
            status: 200,
            body: json!({"sequence":initial.requests[0].body["sequence"]}),
            error: None,
        },
    );
    let completed = step(&mut state, 400, league(PHASE, json!("GameStart")));
    step(
        &mut state,
        500,
        Event::Http {
            id: completed.requests[0].id.clone(),
            status: 200,
            body: json!({"sequence":completed.requests[0].body["sequence"]}),
            error: None,
        },
    );
    let revealed = step(
        &mut state,
        600,
        league(
            GAME,
            json!({"phase":"InProgress","gameData":{
        "gameId":123,"teamOne":[{"puuid":"account-a","championId":64}],
        "teamTwo":[{"puuid":"enemy-private","championId":103}]}}),
        ),
    );
    assert_eq!(
        revealed.requests[0].body["ourTeam"][0]["identity"],
        json!({"puuid":"account-a","gameName":"Test","tagLine":"EUW"})
    );
    assert!(
        revealed.requests[0].body["theirTeam"][0]
            .get("identity")
            .is_none()
    );
}

#[test]
fn hidden_enemy_picks_are_published_when_the_running_match_reveals_them() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let initial = step(&mut state, 200, league(SELECT, selection(64)));
    let first = &initial.requests[0];
    step(
        &mut state,
        300,
        Event::Http {
            id: first.id.clone(),
            status: 200,
            body: json!({"sequence":first.body["sequence"]}),
            error: None,
        },
    );
    let final_select = step(&mut state, 400, league(PHASE, json!("GameStart")));
    let final_request = &final_select.requests[0];
    step(
        &mut state,
        500,
        Event::Http {
            id: final_request.id.clone(),
            status: 200,
            body: json!({"sequence":final_request.body["sequence"]}),
            error: None,
        },
    );
    step(&mut state, 600, league(PHASE, json!("InProgress")));
    let revealed = step(
        &mut state,
        700,
        league(
            "/lol-gameflow/v1/session",
            json!({
                "phase":"InProgress", "gameData":{"gameId":12345,
                  "teamOne":[{"puuid":"enemy-private", "championId":103, "summonerName":"Hidden enemy"}],
                  "teamTwo":[{"puuid":"account-a", "championId":64, "selectedPosition":"JUNGLE"}]},
                "playerCredentials":{"encryptionKey":"never-share-launch-secrets"}
            }),
        ),
    );
    let update = revealed
        .requests
        .iter()
        .find(|request| request.url.ends_with("/updates"))
        .expect("the revealed champions must reach LDS");
    assert_eq!(update.body["ourTeam"][0]["championId"], 64);
    assert_eq!(update.body["theirTeam"][0]["championId"], 103);
    assert_eq!(update.body["theirTeam"][0]["locked"], true);
    assert_eq!(update.body["status"], "completed");
    assert_eq!(update.body["sessionId"], first.body["sessionId"]);
    assert!(
        update.body["sequence"].as_u64().unwrap()
            > final_request.body["sequence"].as_u64().unwrap()
    );
    let content = update.body.to_string();
    assert!(!content.contains("enemy-private"));
    assert!(!content.contains("Hidden enemy"));
    assert!(!content.contains("never-share-launch-secrets"));
}

#[test]
fn connecting_lds_during_a_running_game_sends_the_already_revealed_roster() {
    let mut state = paired();
    state["token"] = Value::Null;
    state["sharing"] = json!(false);
    step(&mut state, 100, league(PHASE, json!("InProgress")));
    step(
        &mut state,
        200,
        league(
            "/lol-gameflow/v1/session",
            json!({"phase":"InProgress","gameData":{"gameId":12345,
        "teamOne":[{"puuid":"account-a","championId":64}],"teamTwo":[{"puuid":"enemy-private","championId":103}]}}),
        ),
    );
    let pair = step(
        &mut state,
        300,
        Event::Action {
            id: "pair".into(),
            fields: BTreeMap::from([("pairing_code".into(), "ONE-USE-CODE".into())]),
        },
    );
    let response = step(
        &mut state,
        400,
        Event::Http {
            id: pair.requests[0].id.clone(),
            status: 200,
            body: json!({"token":"new-token","sourceId":"source-new","teamName":"Team"}),
            error: None,
        },
    );
    let update = response
        .requests
        .iter()
        .find(|request| request.url.ends_with("/updates"))
        .expect("connecting mid-game must immediately publish available picks");
    assert_eq!(update.body["theirTeam"][0]["championId"], 103);
    assert_eq!(update.body["status"], "completed");
}

#[test]
fn revealed_rosters_join_separate_selections_and_ignore_unknown_teams_empty_updates_and_late_champ_select()
 {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("Reconnect")));
    let data = json!({"phase":"InProgress","gameData":{"gameId":56789,
        "teamOne":[{"puuid":"account-a","summonerInternalName":"Own Internal"}],
        "teamTwo":[{"puuid":"enemy-private","summonerInternalName":"Enemy Internal"}],
        "playerChampionSelections":[{"summonerInternalName":"Own Internal","championId":64},{"summonerInternalName":"Enemy Internal","championId":103}]}});
    let revealed = step(
        &mut state,
        200,
        league("/lol-gameflow/v1/session", data.clone()),
    );
    let update = &revealed.requests[0];
    assert_eq!(update.body["theirTeam"][0]["championId"], 103);
    assert!(!revealed.state.to_string().contains("Enemy Internal"));
    assert!(!revealed.state.to_string().contains("enemy-private"));
    step(
        &mut state,
        300,
        Event::Http {
            id: update.id.clone(),
            status: 200,
            body: json!({"sequence":update.body["sequence"]}),
            error: None,
        },
    );
    assert!(
        step(
            &mut state,
            400,
            league("/lol-gameflow/v1/session", data.clone())
        )
        .requests
        .is_empty()
    );
    assert!(
        step(&mut state, 500, league(SELECT, selection(266)))
            .requests
            .is_empty()
    );
    let mut unknown = data.clone();
    unknown["gameData"]["teamOne"][0]["puuid"] = json!("someone-else");
    assert!(
        step(&mut state, 600, league("/lol-gameflow/v1/session", unknown))
            .requests
            .is_empty()
    );
    let mut empty = data;
    empty["gameData"]["teamTwo"] = json!([]);
    assert!(
        step(&mut state, 700, league("/lol-gameflow/v1/session", empty))
            .requests
            .is_empty()
    );
}

#[test]
fn sharing_uses_visible_champions_and_keeps_final_and_cancelled_snapshots() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let output = step(&mut state, 200, league(SELECT, selection(64)));
    assert_eq!(output.requests.len(), 1);
    let request = &output.requests[0];
    assert_eq!(request.body["ourTeam"][0]["championId"], 64);
    assert_eq!(request.body["ourTeam"][0]["locked"], true);
    assert_eq!(
        request.body["ourTeam"][0]["identity"]["puuid"],
        "private-other-player"
    );
    assert!(!request.body.to_string().contains("Hidden"));
    step(
        &mut state,
        300,
        Event::Http {
            id: request.id.clone(),
            status: 200,
            body: json!({"sequence": request.body["sequence"]}),
            error: None,
        },
    );
    let completed = step(&mut state, 400, league(PHASE, json!("GameStart")));
    assert_eq!(completed.state["latest"]["status"], "completed");
    step(&mut state, 500, league(PHASE, json!("ChampSelect")));
    step(&mut state, 600, league(SELECT, selection(266)));
    let cancelled = step(&mut state, 700, league(PHASE, json!("Lobby")));
    assert_eq!(cancelled.state["latest"]["status"], "cancelled");
    assert_eq!(cancelled.state["latest"]["ourTeam"][0]["championId"], 266);
}

#[test]
fn changed_account_cannot_send_until_confirmed_and_start_waits_for_current_identity() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let output = step(&mut state, 200, league(SELECT, selection(64)));
    let id = output.requests[0].id.clone();
    step(
        &mut state,
        300,
        Event::Http {
            id,
            status: 200,
            body: json!({"sequence": 1}),
            error: None,
        },
    );
    let changed = step(
        &mut state,
        400,
        league(
            IDENTITY,
            json!({"puuid": "account-b", "gameName": "Alt", "tagLine": "EUW"}),
        ),
    );
    assert!(
        changed
            .controls
            .iter()
            .any(|control| matches!(control, Control::Button { id, .. } if id == "confirm"))
    );
    assert!(
        step(&mut state, 500, league(SELECT, selection(266)))
            .requests
            .is_empty()
    );
    let confirm = step(
        &mut state,
        600,
        Event::Action {
            id: "confirm".to_owned(),
            fields: BTreeMap::new(),
        },
    );
    assert!(confirm.requests[0].url.ends_with("/identity"));
    let resume = step(
        &mut state,
        700,
        Event::Http {
            id: confirm.requests[0].id.clone(),
            status: 200,
            body: json!({}),
            error: None,
        },
    );
    assert!(
        !resume
            .controls
            .iter()
            .any(|control| matches!(control, Control::Button { id, .. } if id == "confirm"))
    );
    assert_eq!(resume.requests[0].body["identity"]["puuid"], "account-b");
    assert!(
        step(&mut state, 800, Event::Start).requests.is_empty(),
        "startup must discover the currently logged-in account first"
    );
}

#[test]
fn new_updates_do_not_extend_the_retry_budget_and_only_the_latest_is_pending() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let mut output = step(&mut state, 200, league(SELECT, selection(64)));
    let mut now = 200;
    for (index, next_attempt) in [2_201, 6_202, 14_203, 30_204, 999_999]
        .into_iter()
        .enumerate()
    {
        let id = output.requests[0].id.clone();
        step(
            &mut state,
            now + 1,
            Event::Http {
                id,
                status: 503,
                body: Value::Null,
                error: None,
            },
        );
        step(
            &mut state,
            now + 2,
            league(SELECT, selection(101 + index as u64)),
        );
        now = next_attempt;
        output = step(&mut state, now, Event::Tick);
        if index < 4 {
            assert_eq!(output.requests.len(), 1);
        }
    }
    assert!(
        output
            .controls
            .iter()
            .any(|control| matches!(control, Control::Button { id, .. } if id == "retry"))
    );
    assert!(step(&mut state, 999_999, Event::Tick).requests.is_empty());
    let resumed = step(
        &mut state,
        1_000_000,
        Event::Action {
            id: "retry".to_owned(),
            fields: BTreeMap::new(),
        },
    );
    assert_eq!(resumed.requests.len(), 1);
    assert_eq!(resumed.requests[0].body["ourTeam"][0]["championId"], 105);
}

#[test]
fn an_old_pairing_response_cannot_restore_an_unpaired_account() {
    let mut state = paired();
    state["in_flight"] = json!("pair-12");
    step(
        &mut state,
        100,
        Event::Action {
            id: "unpair".to_owned(),
            fields: BTreeMap::new(),
        },
    );
    let output = step(
        &mut state,
        200,
        Event::Http {
            id: "pair-12".to_owned(),
            status: 200,
            body: json!({"token": "old-token", "sourceId": "old-source"}),
            error: None,
        },
    );
    assert!(output.state["token"].is_null());
}

#[test]
fn changing_team_republishes_current_state_without_a_new_pairing() {
    let mut state = paired();
    state["team_id"] = json!("team-a");
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let output = step(&mut state, 200, league(SELECT, selection(64)));
    step(
        &mut state,
        300,
        Event::Http {
            id: output.requests[0].id.clone(),
            status: 200,
            body: json!({"sequence": 1, "teamId": "team-a", "teamName": "First team"}),
            error: None,
        },
    );
    state["next_heartbeat"] = json!(400);
    let heartbeat = step(&mut state, 400, Event::Tick);
    let moved = step(
        &mut state,
        500,
        Event::Http {
            id: heartbeat.requests[0].id.clone(),
            status: 200,
            body: json!({"sequence": 1, "teamId": "team-b", "teamName": "Second team"}),
            error: None,
        },
    );
    assert!(
        moved.controls.iter().any(
            |control| matches!(control, Control::Label { text } if text == "Team: Second team")
        )
    );
    assert_eq!(moved.requests[0].token.as_deref(), Some("test-token"));
    assert!(
        moved.requests[0].body["sequence"]
            .as_u64()
            .expect("new sequence")
            > 1
    );
    assert_eq!(moved.requests[0].body["ourTeam"][0]["championId"], 64);
}

fn acknowledge_update(request: &HttpRequest) -> Event {
    Event::Http {
        id: request.id.clone(),
        status: 200,
        body: json!({"sequence":request.body["sequence"]}),
        error: None,
    }
}

fn running_game(id: u64) -> Event {
    league(
        GAME,
        json!({"phase":"InProgress","gameData":{
            "gameId":id, "teamOne":[{"puuid":"account-a","championId":64}],
            "teamTwo":[{"puuid":"enemy","championId":103}]
        }}),
    )
}

#[test]
fn restart_after_champion_select_keeps_bans_and_allied_identity_through_reveal() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let mut draft = selection(64);
    draft["myTeam"] = json!([{"cellId":3,"championId":64,"puuid":"account-a",
        "summonerInfo":{"gameName":"Test","tagLine":"EUW"}}]);
    draft["actions"] = json!([[{"actorCellId":3,"type":"ban","completed":true,"championId":1}]]);
    let selected = step(&mut state, 200, league(SELECT, draft));
    step(&mut state, 300, acknowledge_update(&selected.requests[0]));
    step(&mut state, 400, Event::Start);
    assert!(
        step(&mut state, 500, league(PHASE, json!("InProgress")))
            .requests
            .is_empty()
    );
    let identified = step(
        &mut state,
        600,
        league(
            IDENTITY,
            json!({"puuid": "account-a", "gameName": "Test", "tagLine": "EUW"}),
        ),
    );
    let completed = &identified.requests[0];
    assert_eq!(completed.body["status"], "completed");
    assert_eq!(completed.body["ourTeam"][0]["championId"], 64);
    assert_eq!(completed.body["ourTeam"][0]["banChampionId"], 1);
    step(&mut state, 700, acknowledge_update(completed));
    let revealed = step(&mut state, 800, running_game(123));
    let body = &revealed.requests[0].body;
    assert_eq!(body["sessionId"], completed.body["sessionId"]);
    assert_eq!(body["ourTeam"][0]["cellId"], 0);
    assert_eq!(body["theirTeam"][0]["championId"], 103);
    assert_eq!(body["ourBans"], json!([1]));
    assert_eq!(body["theirBans"], json!([2]));
    assert_eq!(body["ourTeam"][0]["banChampionId"], 1);
    assert_eq!(
        body["ourTeam"][0]["identity"],
        json!({"puuid":"account-a","gameName":"Test","tagLine":"EUW"})
    );
    step(&mut state, 900, acknowledge_update(&revealed.requests[0]));
    let next = step(&mut state, 1000, running_game(456));
    let fresh = &next.requests[0].body;
    assert_ne!(fresh["sessionId"], body["sessionId"]);
    assert_eq!(fresh["ourBans"], json!([]));
    assert_eq!(fresh["theirBans"], json!([]));
    assert!(fresh["ourTeam"][0].get("banChampionId").is_none());
    assert_eq!(
        fresh["ourTeam"][0]["identity"],
        json!({"puuid":"account-a"})
    );
}

#[test]
fn restarting_into_a_running_game_does_not_restore_a_cancelled_draft() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let live = step(&mut state, 200, league(SELECT, selection(64)));
    step(&mut state, 300, acknowledge_update(&live.requests[0]));
    let cancelled = step(&mut state, 400, league(PHASE, json!("Lobby")));
    assert_eq!(cancelled.requests[0].body["status"], "cancelled");
    step(&mut state, 500, acknowledge_update(&cancelled.requests[0]));
    step(&mut state, 600, Event::Start);
    step(&mut state, 700, league(PHASE, json!("InProgress")));
    step(
        &mut state,
        800,
        league(
            IDENTITY,
            json!({"puuid":"account-a","gameName":"Test","tagLine":"EUW"}),
        ),
    );
    let revealed = step(&mut state, 900, running_game(456));
    let body = &revealed.requests[0].body;
    assert_eq!(body["ourBans"], json!([]));
    assert_eq!(body["theirBans"], json!([]));
    assert_ne!(body["sessionId"], live.requests[0].body["sessionId"]);
}

#[test]
fn reveal_only_inherits_personal_details_for_a_unique_ally_on_both_rosters() {
    for (prior, incoming) in [(1, 2), (2, 1), (1, 0)] {
        let mut state = paired();
        step(&mut state, 100, league(PHASE, json!("ChampSelect")));
        let mut draft = selection(64);
        draft["myTeam"] = json!([{"cellId":0,"puuid":"account-a","championId":64}]);
        for cell in 1..=prior {
            draft["myTeam"].as_array_mut().unwrap().push(json!({
                "cellId":cell,"puuid":"ally","championId":22,"gameName":"Ally","tagLine":"EUW"
            }));
        }
        draft["actions"] =
            json!([[{"actorCellId":1,"type":"ban","completed":true,"championId":1}]]);
        let live = step(&mut state, 200, league(SELECT, draft));
        assert_eq!(live.requests[0].body["ourTeam"][1]["banChampionId"], 1);
        step(&mut state, 300, league(PHASE, json!("GameStart")));
        let mut allies = vec![json!({"puuid":"account-a","championId":64})];
        if incoming == 0 {
            allies.push(json!({"championId":22}));
        } else {
            allies.extend((0..incoming).map(|_| json!({"puuid":"ally","championId":22})));
        }
        step(
            &mut state,
            400,
            league(
                GAME,
                json!({"phase":"InProgress","gameData":{
            "gameId":123,"teamOne":allies,"teamTwo":[{"puuid":"enemy","championId":103}]}}),
            ),
        );
        let update = step(&mut state, 500, acknowledge_update(&live.requests[0]));
        let body = &update.requests[0].body;
        assert_eq!(body["ourBans"], json!([1]));
        assert_eq!(body["theirTeam"][0]["championId"], 103);
        for ally in &body["ourTeam"].as_array().unwrap()[1..] {
            assert!(
                ally.get("banChampionId").is_none(),
                "{prior} previous, {incoming} revealed"
            );
            assert!(ally["identity"].get("gameName").is_none());
        }
    }
}

#[test]
fn account_changes_during_confirmation_require_another_confirmation() {
    let mut state = paired();
    step(
        &mut state,
        100,
        league(
            IDENTITY,
            json!({"puuid": "account-b", "gameName": "Alt", "tagLine": "EUW"}),
        ),
    );
    let confirm = step(
        &mut state,
        200,
        Event::Action {
            id: "confirm".to_owned(),
            fields: BTreeMap::new(),
        },
    );
    step(
        &mut state,
        300,
        league(
            IDENTITY,
            json!({"puuid": "account-c", "gameName": "Other", "tagLine": "EUW"}),
        ),
    );
    let output = step(
        &mut state,
        400,
        Event::Http {
            id: confirm.requests[0].id.clone(),
            status: 200,
            body: json!({}),
            error: None,
        },
    );
    assert_eq!(output.state["confirmed_puuid"], "account-b");
    assert_eq!(output.state["account_paused"], true);
    assert!(output.requests.is_empty());
}

#[test]
fn unpairing_during_an_upload_does_not_exceed_the_hosts_request_limit() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let upload = step(&mut state, 200, league(SELECT, selection(64)));
    assert_eq!(upload.requests.len(), 1);
    let unpaired = step(
        &mut state,
        300,
        Event::Action {
            id: "unpair".to_owned(),
            fields: BTreeMap::new(),
        },
    );
    assert!(unpaired.requests.is_empty());
    assert!(unpaired.state["token"].is_null());
}

#[test]
fn acknowledging_an_older_snapshot_sends_the_newest_and_ignores_late_replies() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let first = step(&mut state, 200, league(SELECT, selection(64)));
    assert!(
        step(&mut state, 250, league(SELECT, selection(266)))
            .requests
            .is_empty()
    );
    let reply = Event::Http {
        id: first.requests[0].id.clone(),
        status: 200,
        body: json!({"sequence": first.requests[0].body["sequence"]}),
        error: None,
    };
    let next = step(&mut state, 300, reply.clone());
    assert_eq!(next.requests.len(), 1);
    assert_eq!(next.requests[0].body["ourTeam"][0]["championId"], 266);
    assert!(
        next.requests[0].body["sequence"].as_u64() > first.requests[0].body["sequence"].as_u64()
    );
    let before = state.clone();
    let ignored = step(&mut state, 1_000_000, reply);
    assert!(ignored.requests.is_empty());
    assert_eq!(
        ignored.state, before,
        "a stale response cannot advance retry timers or clear the current request"
    );
}

#[test]
fn sixty_second_delivery_window_requires_manual_retry_before_sending_again() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let first = step(&mut state, 200, league(SELECT, selection(64)));
    step(
        &mut state,
        201,
        Event::Http {
            id: first.requests[0].id.clone(),
            status: 503,
            body: Value::Null,
            error: None,
        },
    );
    let expired = step(&mut state, 60_200, Event::Tick);
    assert!(expired.requests.is_empty());
    assert!(
        expired
            .controls
            .iter()
            .any(|control| matches!(control, Control::Button { id, .. } if id == "retry"))
    );
    assert!(
        step(&mut state, 60_300, league(SELECT, selection(266)))
            .requests
            .is_empty()
    );
    let retry = step(
        &mut state,
        60_400,
        Event::Action {
            id: "retry".to_owned(),
            fields: BTreeMap::new(),
        },
    );
    assert_eq!(retry.requests.len(), 1);
    assert_eq!(retry.requests[0].body["ourTeam"][0]["championId"], 266);
}

#[test]
fn stale_sequence_repair_keeps_backoff_and_sends_the_newest_snapshot() {
    let mut state = paired();
    step(&mut state, 100, league(PHASE, json!("ChampSelect")));
    let first = step(&mut state, 200, league(SELECT, selection(64)));
    let rebased = step(
        &mut state,
        300,
        Event::Http {
            id: first.requests[0].id.clone(),
            status: 409,
            body: json!({"code": "stale_sequence", "sequence": 100}),
            error: None,
        },
    );
    assert!(rebased.requests.is_empty());
    assert!(
        step(&mut state, 400, league(SELECT, selection(266)))
            .requests
            .is_empty()
    );
    assert!(step(&mut state, 2299, Event::Tick).requests.is_empty());
    let retry = step(&mut state, 2300, Event::Tick);
    assert_eq!(retry.requests.len(), 1);
    assert_eq!(retry.requests[0].body["sequence"], 102);
    assert_eq!(retry.requests[0].body["ourTeam"][0]["championId"], 266);
}

#[test]
fn restarting_from_flat_saved_state_retains_pairing_sequence_and_pending_content() {
    let mut state = paired();
    state["sequence"] = json!(40);
    state["request_counter"] = json!(90);
    state["phase"] = json!("ChampSelect");
    state["session_id"] = json!("existing-session");
    let snapshot = json!({"sessionId": "existing-session", "sequence": 40, "status": "live",
        "identity": state["identity"], "ourTeam": [], "theirTeam": [], "ourBans": [1], "theirBans": []});
    state["latest"] = snapshot.clone();
    state["pending"] = snapshot;
    state["in_flight"] = json!("update-90");
    assert!(step(&mut state, 100, Event::Start).requests.is_empty());
    let resumed = step(
        &mut state,
        200,
        league(
            IDENTITY,
            json!({"puuid": "account-a", "gameName": "Test", "tagLine": "EUW"}),
        ),
    );
    assert_eq!(resumed.requests.len(), 1);
    assert_eq!(resumed.requests[0].token.as_deref(), Some("test-token"));
    assert_eq!(resumed.requests[0].id, "update-91");
    assert_eq!(resumed.requests[0].body["sequence"], 40);
    assert_eq!(resumed.requests[0].body["ourBans"], json!([1]));
    assert!(
        resumed.state.get("delivery").is_none(),
        "the persisted state keeps its existing flat format"
    );
}

#[test]
fn pairing_locks_its_server_until_the_result_arrives() {
    let mut state = Value::Null;
    step(&mut state, 100, Event::Start);
    step(
        &mut state,
        200,
        league(
            IDENTITY,
            json!({"puuid": "account-a", "gameName": "Test", "tagLine": "EUW"}),
        ),
    );
    let pairing = step(
        &mut state,
        300,
        Event::Action {
            id: "pair".to_owned(),
            fields: BTreeMap::from([
                (
                    "server_url".to_owned(),
                    "https://first.example.test".to_owned(),
                ),
                ("pairing_code".to_owned(), "ABCD-1234-EFAB-5678".to_owned()),
            ]),
        },
    );
    assert!(pairing.controls.iter().any(|control| matches!(control, Control::Input { id, read_only: true, .. } if id == "server_url")));
    let changed = step(
        &mut state,
        400,
        Event::Action {
            id: "server_url".to_owned(),
            fields: BTreeMap::from([(
                "server_url".to_owned(),
                "https://second.example.test".to_owned(),
            )]),
        },
    );
    assert!(changed.requests.is_empty());
    assert!(changed.controls.iter().any(|control| matches!(control, Control::Input { id, value, .. } if id == "server_url" && value == "https://first.example.test")));
    let paired = step(
        &mut state,
        500,
        Event::Http {
            id: pairing.requests[0].id.clone(),
            status: 200,
            body: json!({"token": "first-server-token", "sourceId": "source-a", "teamName": "Team"}),
            error: None,
        },
    );
    assert!(paired.requests.is_empty());
    let heartbeat = step(&mut state, 15_500, Event::Tick);
    assert!(
        heartbeat.requests[0]
            .url
            .starts_with("https://first.example.test/")
    );
    assert_eq!(
        heartbeat.requests[0].token.as_deref(),
        Some("first-server-token")
    );
}
