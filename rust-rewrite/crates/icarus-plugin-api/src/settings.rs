//! Declared settings: the switch most plugins need instead of a table.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::manifest::Manifest;

/// What a setting holds. A `Secret` never lands in `jsonb`: it goes to the vault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    Text,
    Bool,
    Select,
    Secret,
}

impl SettingKind {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Bool => "bool",
            Self::Select => "select",
            Self::Secret => "secret",
        }
    }
}

/// Where a setting may be written. Precedence is user → group → install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Install,
    Group,
    User,
}

impl ScopeKind {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Group => "group",
            Self::User => "user",
        }
    }
}

/// One declared key. The same declaration drives the panel form and the resolution.
pub struct SettingDef {
    pub key: &'static str,
    /// The label of the field in the plugin's page.
    pub name: &'static str,
    pub kind: SettingKind,
    /// The scopes it may be written at; the first one is where the panel puts it by default.
    pub scopes: &'static [ScopeKind],
    /// For `Select`: the accepted values.
    pub options: &'static [&'static str],
    /// The fallback when nobody wrote the key. Empty for "no default".
    pub default: &'static str,
}

impl SettingDef {
    /// A plain text setting, installation-scoped, no default.
    pub const fn text(key: &'static str, name: &'static str) -> Self {
        Self {
            key,
            name,
            kind: SettingKind::Text,
            scopes: &[ScopeKind::Install],
            options: &[],
            default: "",
        }
    }

    pub const fn boolean(key: &'static str, name: &'static str, default: bool) -> Self {
        Self {
            key,
            name,
            kind: SettingKind::Bool,
            scopes: &[ScopeKind::Install],
            options: &[],
            default: if default { "true" } else { "false" },
        }
    }

    pub const fn select(
        key: &'static str,
        name: &'static str,
        options: &'static [&'static str],
        default: &'static str,
    ) -> Self {
        Self {
            key,
            name,
            kind: SettingKind::Select,
            scopes: &[ScopeKind::Install],
            options,
            default,
        }
    }

    pub const fn secret(key: &'static str, name: &'static str) -> Self {
        Self {
            key,
            name,
            kind: SettingKind::Secret,
            scopes: &[ScopeKind::Install],
            options: &[],
            default: "",
        }
    }

    /// Also writable per group: "this personality for this group".
    pub const fn per_group(mut self) -> Self {
        self.scopes = &[ScopeKind::Group, ScopeKind::User, ScopeKind::Install];
        self
    }

    pub const fn per_user(mut self) -> Self {
        self.scopes = &[ScopeKind::User, ScopeKind::Install];
        self
    }

    pub fn allows(&self, scope: ScopeKind) -> bool {
        self.scopes.contains(&scope)
    }

    /// The declared default as the value a plugin reads.
    pub fn default_value(&self) -> Option<Value> {
        if self.default.is_empty() {
            return None;
        }
        Some(match self.kind {
            SettingKind::Bool => Value::Bool(self.default == "true"),
            _ => Value::String(self.default.to_owned()),
        })
    }
}

/// The resolved settings for one call: every declared key of the plugin, the winning scope
/// already chosen. Defaults fill the gaps.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    values: BTreeMap<String, Value>,
}

impl Settings {
    pub fn new(values: BTreeMap<String, Value>) -> Self {
        Self { values }
    }

    /// Fill in the declared defaults for the keys nobody wrote.
    pub fn with_defaults(mut self, keys: &[SettingDef]) -> Self {
        for key in keys {
            if !self.values.contains_key(key.key)
                && let Some(default) = key.default_value()
            {
                self.values.insert(key.key.to_owned(), default);
            }
        }
        Self {
            values: self.values,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn text(&self, key: &str) -> Option<String> {
        self.get(key).and_then(|value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Null => None,
            other => Some(other.to_string()),
        })
    }

    pub fn boolean(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|value| match value {
            Value::Bool(flag) => Some(*flag),
            Value::String(text) => match text.as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            _ => None,
        })
    }

    pub fn as_map(&self) -> &BTreeMap<String, Value> {
        &self.values
    }
}

/// The env var a pi extension reads its settings from (D14): one JSON object per plugin,
/// fixed at session start.
pub fn settings_env(manifest: &Manifest) -> String {
    format!("ICARUS_PLUGIN_{}_SETTINGS", manifest.id.to_uppercase())
}

/// The env var of one setting: `ICARUS_PLUGIN_CLOCK_FORMAT`.
pub fn setting_env(manifest: &Manifest, key: &str) -> String {
    format!(
        "ICARUS_PLUGIN_{}_{}",
        manifest.id.to_uppercase(),
        key.to_uppercase()
    )
}
