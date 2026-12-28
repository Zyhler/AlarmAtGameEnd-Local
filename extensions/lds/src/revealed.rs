//! Reduce a running match's revealed roster to the existing public draft shape.
use serde_json::{Value, json};

pub(super) fn selection(mut ours: Value, theirs: Value, previous: Option<&Value>) -> Value {
    super::player_identity::retain_allied_details(&mut ours, previous);
    let bans = |key: &str| {
        previous
            .and_then(|draft| draft[key].as_array())
            .map_or(&[][..], Vec::as_slice)
    };
    json!({
        "ourTeam": ours, "theirTeam": theirs,
        "ourBans": bans("ourBans"), "theirBans": bans("theirBans"),
    })
}

fn same_player(left: &Value, right: &Value) -> bool {
    ["puuid", "summonerInternalName"].iter().any(|key| {
        left[*key]
            .as_str()
            .filter(|value| !value.is_empty())
            .is_some_and(|value| right[*key].as_str() == Some(value))
    }) || left["summonerId"]
        .as_u64()
        .filter(|id| *id != 0)
        .is_some_and(|id| right["summonerId"].as_u64() == Some(id))
}

fn position(player: &Value) -> &'static str {
    let value = ["assignedPosition", "selectedPosition", "position"]
        .iter()
        .find_map(|field| player[*field].as_str())
        .unwrap_or("");
    match value.to_ascii_lowercase().as_str() {
        "top" => "top",
        "jungle" => "jungle",
        "mid" | "middle" => "middle",
        "adc" | "bottom" | "bot" => "bottom",
        "support" | "utility" => "utility",
        _ => "",
    }
}

fn picks(players: &[Value], choices: &[Value], offset: usize, allied: bool) -> Option<Vec<Value>> {
    players.iter().enumerate().map(|(index, player)| {
        let valid_champion = |value: &Value| value["championId"].as_u64().filter(|id| (1..=100_000).contains(id));
        let champion = valid_champion(player).or_else(|| choices.iter().find(|choice| same_player(player, choice)).and_then(valid_champion))?;
        let mut pick = json!({"cellId":index + offset,"championId":champion,"hoverId":0,"locked":true,"position":position(player)});
        if allied { super::player_identity::attach(&mut pick, player); }
        Some(pick)
    }).collect()
}

pub(super) fn roster(data: &Value, puuid: &str) -> Option<(u64, Value, Value)> {
    let game = &data["gameData"];
    let game_id = game["gameId"].as_u64().filter(|id| *id > 0)?;
    let one = game["teamOne"]
        .as_array()
        .filter(|team| !team.is_empty() && team.len() <= 10)?;
    let two = game["teamTwo"]
        .as_array()
        .filter(|team| !team.is_empty() && team.len() <= 10)?;
    let in_one = one
        .iter()
        .any(|player| player["puuid"].as_str() == Some(puuid));
    let in_two = two
        .iter()
        .any(|player| player["puuid"].as_str() == Some(puuid));
    if puuid.is_empty() || in_one == in_two {
        return None;
    }
    let (ours, theirs) = if in_one { (one, two) } else { (two, one) };
    let choices = game["playerChampionSelections"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if choices.len() > 20 {
        return None;
    }
    Some((
        game_id,
        json!(picks(ours, choices, 0, true)?),
        json!(picks(theirs, choices, ours.len(), false)?),
    ))
}
