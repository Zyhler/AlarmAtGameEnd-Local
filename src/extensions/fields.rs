//! Owns native edits, explicit resets, saved settings and user-granted network origins.

use alarm_extension_sdk::Control;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize, Deserialize)]
struct NetworkGrant {
    setting: String,
    origin: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct StoredFields {
    // Keep the original encrypted host-state key for migration.
    fields: BTreeMap<String, String>,
    field_resets: BTreeMap<String, u64>,
    network_grant: Option<NetworkGrant>,
    field_version: u32,
}

struct Field {
    value: String,
    secret: bool,
    read_only: bool,
    visible: bool,
    reset_version: u64,
}

pub(super) struct Editor<'a> {
    pub value: &'a mut String,
    pub secret: bool,
    pub read_only: bool,
}

#[derive(Default)]
pub(super) struct Fields {
    entries: BTreeMap<String, Field>,
    actions: BTreeSet<String>,
    network_setting: String,
    grant: Option<NetworkGrant>,
    legacy: bool,
}

impl Fields {
    pub(super) fn restore(stored: StoredFields, network_setting: &str) -> Self {
        let legacy = stored.field_version == 0;
        let grant = stored.network_grant.or_else(|| {
            legacy
                .then(|| stored.fields.get(network_setting))
                .flatten()
                .and_then(|value| origin(value))
                .map(|origin| NetworkGrant {
                    setting: network_setting.to_owned(),
                    origin,
                })
        });
        let mut fields = Self {
            entries: stored
                .fields
                .into_iter()
                .map(|(id, value)| {
                    let reset_version = stored.field_resets.get(&id).copied().unwrap_or(0);
                    (
                        id,
                        Field {
                            value,
                            secret: false,
                            read_only: true,
                            visible: false,
                            reset_version,
                        },
                    )
                })
                .collect(),
            grant,
            legacy,
            ..Self::default()
        };
        fields.configure(network_setting);
        fields
    }

    pub(super) fn configure(&mut self, network_setting: &str) {
        self.network_setting = network_setting.to_owned();
        if self.grant.as_ref().is_some_and(|grant| {
            grant.setting != network_setting
                || origin(&grant.origin).as_deref() != Some(grant.origin.as_str())
        }) {
            self.grant = None;
        }
    }

    pub(super) fn reconcile(&mut self, controls: &[Control]) {
        let visible: BTreeSet<_> = controls
            .iter()
            .filter_map(|control| match control {
                Control::Input { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        // Old snapshots did not classify secrets. Keep only currently declared settings on migration.
        if self.legacy {
            self.entries.retain(|id, _| visible.contains(id.as_str()));
            self.legacy = false;
        }
        self.actions.clear();
        for field in self.entries.values_mut() {
            field.visible = false;
        }
        for control in controls {
            match control {
                Control::Input {
                    id,
                    value,
                    secret,
                    read_only,
                    reset_version,
                    ..
                } => {
                    self.actions.insert(id.clone());
                    let field = self.entries.entry(id.clone()).or_insert_with(|| Field {
                        value: value.clone(),
                        secret: *secret,
                        read_only: *read_only,
                        visible: true,
                        reset_version: *reset_version,
                    });
                    if field.secret != *secret || *read_only || *reset_version > field.reset_version
                    {
                        field.value = value.clone();
                    }
                    field.secret = *secret;
                    field.read_only = *read_only;
                    field.visible = true;
                    field.reset_version = field.reset_version.max(*reset_version);
                }
                Control::Button { id, .. } => {
                    self.actions.insert(id.clone());
                }
                Control::Label { .. } => {}
            }
        }
        self.entries
            .retain(|_, field| !field.secret || field.visible);
    }

    pub(super) fn editor(&mut self, id: &str) -> Option<Editor<'_>> {
        self.entries
            .get_mut(id)
            .filter(|field| field.visible)
            .map(|field| Editor {
                value: &mut field.value,
                secret: field.secret,
                read_only: field.read_only,
            })
    }

    /// Called only by the native editing adapter, never by returned guest controls.
    pub(super) fn edited(&mut self, id: &str) {
        if id == self.network_setting
            && let Some(field) = self.entries.get(id)
            && field.visible
            && !field.read_only
            && !field.secret
        {
            self.grant = origin(&field.value).map(|origin| NetworkGrant {
                setting: id.to_owned(),
                origin,
            });
        }
    }

    pub(super) fn values(&self) -> BTreeMap<String, String> {
        self.entries
            .iter()
            .filter(|(_, field)| field.visible)
            .map(|(id, field)| (id.clone(), field.value.clone()))
            .collect()
    }

    pub(super) fn action(&self, id: &str) -> Option<BTreeMap<String, String>> {
        if !self.actions.contains(id) {
            return None;
        }
        Some(self.values())
    }

    pub(super) fn suspend(&mut self) {
        self.entries
            .retain(|id, field| !field.secret && (!self.legacy || id == &self.network_setting));
    }

    pub(super) fn network_origin(&self) -> Option<&str> {
        self.grant.as_ref().map(|grant| grant.origin.as_str())
    }

    pub(super) fn snapshot(&self) -> StoredFields {
        let remembered: Vec<_> = self
            .entries
            .iter()
            .filter(|(id, field)| !field.secret && (!self.legacy || *id == &self.network_setting))
            .collect();
        StoredFields {
            fields: remembered
                .iter()
                .map(|(id, field)| ((*id).clone(), field.value.clone()))
                .collect(),
            field_resets: remembered
                .iter()
                .map(|(id, field)| ((*id).clone(), field.reset_version))
                .collect(),
            network_grant: self.grant.clone(),
            field_version: 1,
        }
    }
}

fn origin(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value.trim()).ok()?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !url.username().is_empty()
        || url.password().is_some()
        || !(url.scheme() == "https" || local && url.scheme() == "http")
    {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(id: &str, value: &str, secret: bool, reset_version: u64) -> Control {
        Control::Input {
            id: id.to_owned(),
            label: id.to_owned(),
            value: value.to_owned(),
            secret,
            read_only: false,
            reset_version,
        }
    }

    fn edit(fields: &mut Fields, id: &str, value: &str) {
        *fields.editor(id).expect("visible input").value = value.to_owned();
        fields.edited(id);
    }

    #[test]
    fn background_updates_preserve_edits_and_explicit_resets_apply_once() {
        let mut fields = Fields::default();
        fields.reconcile(&[input("text", "initial", false, 0)]);
        edit(&mut fields, "text", "typing");
        fields.reconcile(&[input("text", "background default", false, 0)]);
        assert_eq!(fields.values()["text"], "typing");
        fields.reconcile(&[input("text", "", false, 1)]);
        assert_eq!(fields.values()["text"], "");
        edit(&mut fields, "text", "new typing");
        fields.reconcile(&[input("text", "", false, 1)]);
        assert_eq!(fields.values()["text"], "new typing");
    }

    #[test]
    fn settings_survive_restoration_but_secrets_do_not_survive_hiding_or_suspension() {
        let controls = [input("url", "", false, 0), input("code", "", true, 0)];
        let mut fields = Fields::restore(StoredFields::default(), "url");
        fields.reconcile(&controls);
        edit(&mut fields, "url", "https://lds.example.test/");
        edit(&mut fields, "code", "one-time-code");
        let stored = serde_json::to_value(fields.snapshot()).expect("stored settings");
        assert!(!stored.to_string().contains("one-time-code"));
        fields.reconcile(&controls[..1]);
        fields.reconcile(&controls);
        assert_eq!(fields.values()["code"], "");
        edit(&mut fields, "code", "another-code");
        fields.suspend();
        fields.reconcile(&controls);
        assert_eq!(fields.values()["code"], "");
        let mut restored = Fields::restore(
            serde_json::from_value(stored).expect("saved settings"),
            "url",
        );
        restored.reconcile(&controls);
        assert_eq!(restored.values()["url"], "https://lds.example.test/");
        assert_eq!(restored.values()["code"], "");
        assert_eq!(restored.network_origin(), Some("https://lds.example.test"));
    }

    #[test]
    fn guest_defaults_resets_and_read_only_values_cannot_grant_network_access() {
        let mut fields = Fields::restore(StoredFields::default(), "url");
        fields.reconcile(&[input("url", "https://guest.example.test", false, 0)]);
        assert_eq!(fields.network_origin(), None);
        edit(&mut fields, "url", "https://chosen.example.test/path");
        let mut guest = input("url", "https://other.example.test", false, 1);
        fields.reconcile(&[guest.clone()]);
        assert_eq!(fields.values()["url"], "https://other.example.test");
        assert_eq!(fields.network_origin(), Some("https://chosen.example.test"));
        if let Control::Input { read_only, .. } = &mut guest {
            *read_only = true;
        }
        fields.reconcile(&[guest]);
        assert_eq!(
            fields.action("url").expect("known action")["url"],
            "https://other.example.test"
        );
        assert!(fields.action("hidden").is_none());
        assert_eq!(fields.network_origin(), Some("https://chosen.example.test"));
        fields.configure("different_setting");
        assert_eq!(fields.network_origin(), None);
    }

    #[test]
    fn legacy_state_migrates_settings_and_discards_hidden_and_visible_secrets() {
        let stored = serde_json::from_value(json!({"fields": {"url": "https://lds.example.test", "code": "old-code", "hidden": "old-hidden-code"}})).expect("legacy fields");
        let mut fields = Fields::restore(stored, "url");
        fields.reconcile(&[input("url", "", false, 0), input("code", "", true, 0)]);
        assert_eq!(fields.values()["url"], "https://lds.example.test");
        assert_eq!(fields.values()["code"], "");
        let migrated = serde_json::to_value(fields.snapshot()).expect("migrated settings");
        assert!(!migrated.to_string().contains("old-code"));
        assert!(!migrated.to_string().contains("old-hidden-code"));
        assert_eq!(fields.network_origin(), Some("https://lds.example.test"));
    }

    #[test]
    fn unapproved_defaults_do_not_gain_permission_after_restart_and_resets_remain_consumed() {
        let mut fields = Fields::restore(StoredFields::default(), "url");
        fields.reconcile(&[input("url", "https://default.example.test", false, 1)]);
        edit(&mut fields, "url", "https://typed.example.test");
        fields.reconcile(&[input("url", "https://default.example.test", false, 2)]);
        edit(&mut fields, "url", "https://later.example.test");
        let mut restored = Fields::restore(fields.snapshot(), "url");
        restored.reconcile(&[input("url", "https://default.example.test", false, 2)]);
        assert_eq!(restored.values()["url"], "https://later.example.test");
        let mut unapproved = Fields::restore(StoredFields::default(), "url");
        unapproved.reconcile(&[input("url", "https://default.example.test", false, 0)]);
        let restarted = Fields::restore(unapproved.snapshot(), "url");
        assert_eq!(restarted.network_origin(), None);
    }
}
