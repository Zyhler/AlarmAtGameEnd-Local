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

pub(super) fn retain_names(picks: &mut Value, previous: &Option<Value>) {
    let Some(previous) = previous
        .as_ref()
        .and_then(|value| value["ourTeam"].as_array())
    else {
        return;
    };
    for pick in picks.as_array_mut().into_iter().flatten() {
        let Some(puuid) = pick["identity"]["puuid"].as_str() else {
            continue;
        };
        if names(&pick["identity"]).is_none()
            && let Some(identity) = previous
                .iter()
                .map(|pick| &pick["identity"])
                .find(|identity| {
                    identity["puuid"].as_str() == Some(puuid) && names(identity).is_some()
                })
        {
            pick["identity"]["gameName"] = identity["gameName"].clone();
            pick["identity"]["tagLine"] = identity["tagLine"].clone();
        }
    }
}
