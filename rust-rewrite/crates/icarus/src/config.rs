//! What an installation cannot start without (spec §13). Everything else lives in the panel.

use std::{env, path::Path, path::PathBuf};

use anyhow::Context;
use serde::Deserialize;

use crate::access::Access;

/// The pi version from `pi.version`: the same tag for the `icarus-pi:<version>` image.
const PI_VERSION: &str = include_str!("../../../pi.version");

/// The default provider is DeepInfra, as in the old Icarus.
pub const DEFAULT_PI_PROVIDER: &str = "deepinfra";
pub const DEFAULT_PI_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash";
pub const DEFAULT_PI_API_KEY_ENV: &str = "DEEPINFRA_API_KEY";

/// The header the SSO proxy uses to name the signed-in person (Authelia/nginx — `Remote-User`).
pub const DEFAULT_PANEL_USER_HEADER: &str = "Remote-User";

/// The variable holding the key for pi's built-in providers. For an unknown or custom
/// provider it stays `DEEPINFRA_API_KEY`; the name can be overridden with `ICARUS_PI_API_KEY_ENV`.
pub fn default_api_key_env(provider: &str) -> &'static str {
    match provider {
        "deepseek" => "DEEPSEEK_API_KEY",
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "google" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "groq" => "GROQ_API_KEY",
        _ => DEFAULT_PI_API_KEY_ENV,
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// PostgreSQL connection string.
    pub database_url: String,
    /// Where to listen for HTTP. The default port comes from `compose.yaml`.
    pub addr: String,
    /// Installation data: pi sessions, chat workspaces, history snapshots, `.secrets`.
    pub data_dir: PathBuf,
    /// The pi image. Built by `./script/pi-image`, tagged `icarus-pi:<pi.version>`.
    pub pi_image: String,
    pub pi_provider: String,
    pub pi_model: String,
    pub pi_thinking: String,
    /// Provider key: goes into the container as `pi_api_key_env`. Never logged.
    pub pi_api_key: Option<String>,
    /// Name of the environment variable holding the key (default `DEEPINFRA_API_KEY`).
    pub pi_api_key_env: String,
    /// When set, `/v1` requires `Authorization: Bearer <key>`.
    pub api_key: Option<String>,
    /// The header the SSO proxy uses to name the person signed into the panel.
    pub panel_user_header: String,
    /// Who counts as signed in when the header is missing. Local runs without a proxy only.
    pub panel_dev_user: Option<String>,
    /// The access level of `panel.devUser`: `guest`, `user` or `admin`. Required with devUser.
    pub panel_dev_role: Option<String>,
}

/// The part of `config.yaml` the service needs now. The rest arrives with the panel.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FileConfig {
    panel: PanelConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PanelConfig {
    user_header: Option<String>,
    dev_user: Option<String>,
    dev_role: Option<String>,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let file = load_file()?;
        let database_url = env::var("DATABASE_URL")
            .map_err(|_| anyhow::anyhow!("DATABASE_URL is not set: see compose.yaml"))?;
        let pi_provider =
            env::var("ICARUS_PI_PROVIDER").unwrap_or_else(|_| DEFAULT_PI_PROVIDER.to_owned());
        let pi_api_key_env = env::var("ICARUS_PI_API_KEY_ENV")
            .unwrap_or_else(|_| default_api_key_env(&pi_provider).to_owned());
        // ICARUS_PI_API_KEY is the general override; otherwise the key comes from the provider's
        // variable (DEEPINFRA_API_KEY by default), so nobody has to export it twice.
        let pi_api_key = env::var("ICARUS_PI_API_KEY")
            .ok()
            .filter(|key| !key.is_empty())
            .or_else(|| env::var(&pi_api_key_env).ok().filter(|key| !key.is_empty()));
        let panel_dev_user = file
            .panel
            .dev_user
            .map(|user| user.trim().to_owned())
            .filter(|user| !user.is_empty());
        let panel_dev_role = file
            .panel
            .dev_role
            .map(|role| role.trim().to_owned())
            .filter(|role| !role.is_empty());
        if panel_dev_user.is_some() && panel_dev_role.is_none() {
            anyhow::bail!("panel.devRole is required when panel.devUser is set");
        }
        if panel_dev_role.is_some() && panel_dev_user.is_none() {
            anyhow::bail!("panel.devRole is set without panel.devUser");
        }
        if let Some(role) = &panel_dev_role
            && Access::parse(role).is_none()
        {
            anyhow::bail!("panel.devRole must be guest, user or admin, not {role}");
        }
        Ok(Self {
            database_url,
            addr: env::var("ICARUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned()),
            data_dir: env::var("ICARUS_DATA_DIR")
                .unwrap_or_else(|_| "./data".to_owned())
                .into(),
            pi_image: env::var("ICARUS_PI_IMAGE")
                .unwrap_or_else(|_| format!("icarus-pi:{}", PI_VERSION.trim())),
            pi_provider,
            pi_model: env::var("ICARUS_PI_MODEL").unwrap_or_else(|_| DEFAULT_PI_MODEL.to_owned()),
            pi_thinking: env::var("ICARUS_PI_THINKING").unwrap_or_else(|_| "off".to_owned()),
            pi_api_key,
            pi_api_key_env,
            api_key: env::var("ICARUS_API_KEY")
                .ok()
                .filter(|key| !key.is_empty()),
            panel_user_header: file
                .panel
                .user_header
                .map(|header| header.trim().to_owned())
                .filter(|header| !header.is_empty())
                .unwrap_or_else(|| DEFAULT_PANEL_USER_HEADER.to_owned()),
            panel_dev_user,
            panel_dev_role,
        })
    }
}

/// `ICARUS_CONFIG`, otherwise `config.yaml` next to the run. Without the file the service lives on env.
fn load_file() -> anyhow::Result<FileConfig> {
    let configured = env::var("ICARUS_CONFIG")
        .ok()
        .filter(|path| !path.trim().is_empty());
    let path = configured
        .clone()
        .unwrap_or_else(|| "config.yaml".to_owned());
    if !Path::new(&path).exists() {
        if configured.is_some() {
            anyhow::bail!("ICARUS_CONFIG points to a missing file: {path}");
        }
        return Ok(FileConfig::default());
    }
    let raw = std::fs::read_to_string(&path).with_context(|| format!("reading {path}"))?;
    if raw.trim().is_empty() {
        return Ok(FileConfig::default());
    }
    serde_yaml::from_str(&raw).with_context(|| format!("parsing {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_env_follows_provider() {
        assert_eq!(default_api_key_env("deepinfra"), "DEEPINFRA_API_KEY");
        assert_eq!(default_api_key_env("deepseek"), "DEEPSEEK_API_KEY");
        assert_eq!(default_api_key_env("openai"), "OPENAI_API_KEY");
    }

    #[test]
    fn panel_is_read_from_yaml() {
        let file: FileConfig = serde_yaml::from_str(
            "panel:\n  userHeader: X-Forwarded-User\n  devUser: probe\n  devRole: admin\n",
        )
        .unwrap();
        assert_eq!(file.panel.user_header.as_deref(), Some("X-Forwarded-User"));
        assert_eq!(file.panel.dev_user.as_deref(), Some("probe"));
        assert_eq!(file.panel.dev_role.as_deref(), Some("admin"));
    }

    #[test]
    fn missing_panel_keeps_defaults() {
        let file: FileConfig = serde_yaml::from_str("host: 0.0.0.0\n").unwrap();
        assert!(file.panel.user_header.is_none());
        assert!(file.panel.dev_user.is_none());
    }
}
