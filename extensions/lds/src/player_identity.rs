//! Keep only bounded allied account fields used to match roster cards.
use serde_json::{Map, Value};

fn text(value: Option<&Value>, max: usize) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.encode_utf16().count() <= max)
}

pub(super) fn attach(pick: &mut Value, player: &Value) {
    let mut identity = Map::new();
    if let Some(puuid) = text(player.get("puuid"), 200).filter(|puuid| {
        puuid
            .chars()
            .any(|character| character != '0' && character != '-')
    }) {
        identity.insert("puuid".into(), Value::String(puuid.into()));
    }
    if player
        .get("nameVisibilityType")
        .and_then(Value::as_str)
        .is_none_or(|value| value == "VISIBLE")
        && let Some((name, tag)) = names(player).or_else(|| names(&player["summonerInfo"]))
    {
        identity.insert("gameName".into(), Value::String(name.into()));
        identity.insert("tagLine".into(), Value::String(tag.into()));
    }
    if !identity.is_empty() {
        pick["identity"] = Value::Object(identity);
    }
}

fn names(row: &Value) -> Option<(&str, &str)> {
    Some((
        text(row.get("gameName"), 100)?,
        text(row.get("tagLine"), 30)?,
    ))
}

fn unique_ally<'a>(team: &'a [Value], puuid: &str) -> Option<&'a Value> {
    let mut matches = team
        .iter()
        .filter(|pick| pick["identity"]["puuid"].as_str() == Some(puuid));
    let ally = matches.next()?;
    matches.next().is_none().then_some(ally)
}

pub(super) fn retain_allied_details(picks: &mut Value, previous: Option<&Value>) {
    let Some(previous) = previous.and_then(|value| value["ourTeam"].as_array()) else {
        return;
    };
    let Some(team) = picks.as_array_mut() else {
        return;
    };
    for index in 0..team.len() {
        let Some(puuid) = team[index]["identity"]["puuid"].as_str() else {
            continue;
        };
        if unique_ally(team, puuid).is_none() {
            continue;
        }
        let Some(old) = unique_ally(previous, puuid) else {
            continue;
        };
        let pick = &mut team[index];
        if let Some(ban) = old.get("banChampionId") {
            pick["banChampionId"] = ban.clone();
        }
        let identity = &old["identity"];
        if names(&pick["identity"]).is_none() && names(identity).is_some() {
            pick["identity"]["gameName"] = identity["gameName"].clone();
            pick["identity"]["tagLine"] = identity["tagLine"].clone();
        }
    }
}
