//! What an installation cannot start without (spec §13). Everything else lives in the panel.

use std::{collections::BTreeMap, env, path::Path, path::PathBuf};

use anyhow::Context;
use serde::Deserialize;

use crate::access::Access;

/// The header the SSO proxy uses to name the signed-in person (Authelia/nginx — `Remote-User`).
pub const DEFAULT_PANEL_USER_HEADER: &str = "Remote-User";

/// Where the schema lives. Both are the same PostgreSQL, so migrations and queries do not care.
#[derive(Debug, Clone)]
pub enum DatabaseSource {
    /// `DATABASE_URL`: a server of its own, as `compose.yaml` starts it for development.
    External(String),
    /// `--embedded`: a server the service starts itself, from the bundled binaries.
    Embedded,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// A server of its own or one the service starts; see [`DatabaseSource`].
    pub database: DatabaseSource,
    /// Where to listen for HTTP. The default port comes from `compose.yaml`.
    pub addr: String,
    /// Installation data: pi sessions, user workspaces, history snapshots, `.secrets`.
    pub data_dir: PathBuf,
    /// The named volume `data_dir` is a mount of. pi runs on the host docker and needs the
    /// daemon's path for it, not the one this process sees; resolved at startup.
    pub data_volume: Option<String>,
    /// Who the service and pi run as, and who owns the data: one number for the whole install.
    pub uid: u32,
    pub gid: u32,
    /// The pi image. Built by `./script/pi-image`, tagged `icarus-pi:<product version>`.
    pub pi_image: String,
    /// The Moli image used by the browser plugin. Built by `./script/browser-image`.
    pub browser_image: String,
    /// Whether cleanup touches only this installation's pi containers (`icarus-pi-<tag>-…`)
    /// instead of every `icarus-pi-*`. On by default: a daemon can host another installation
    /// (another data directory or port), and a watchdog must never remove its live containers.
    /// `ICARUS_PI_ORPHANS=all` restores the old host-wide cleanup.
    pub pi_orphans_own: bool,
    /// When set, `/v1` requires `Authorization: Bearer <key>`.
    pub api_key: Option<String>,
    /// The header the SSO proxy uses to name the person signed into the panel.
    pub panel_user_header: String,
    /// Who counts as signed in when the header is missing. Local runs without a proxy only.
    pub panel_dev_user: Option<String>,
    /// The access level of `panel.devUser`: `guest`, `user` or `admin`. Required with devUser.
    pub panel_dev_role: Option<String>,
    /// The unix socket the pi containers call the service on. `None` switches the bridge off.
    pub bridge_socket: Option<PathBuf>,
    /// The old global `env.TZ` from `config.yaml`, used when a person has no time zone yet.
    /// Once the panel saves a zone for the person, that value wins.
    pub default_timezone: Option<String>,
    /// Bot API base address, overridable for a local stand and tests. The bot token itself is
    /// stored in the vault and managed on the service settings screen.
    pub telegram_api_base: String,
    /// External panel address (`ICARUS_URL` or `url` in `config.yaml`), normalized without a
    /// trailing slash. `None` means the assistant must not invent panel links.
    pub panel_url: Option<String>,
}

/// The part of `config.yaml` the service needs now. The rest arrives with the panel.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FileConfig {
    url: Option<String>,
    panel: PanelConfig,
    #[serde(default)]
    env: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PanelConfig {
    user_header: Option<String>,
    dev_user: Option<String>,
    dev_role: Option<String>,
}

impl Config {
    /// `embedded` — start PostgreSQL inside this process instead of connecting to `DATABASE_URL`.
    pub fn from_env(embedded: bool) -> anyhow::Result<Self> {
        let file = load_file()?;
        let database = if embedded {
            DatabaseSource::Embedded
        } else {
            DatabaseSource::External(env::var("DATABASE_URL").map_err(|_| {
                anyhow::anyhow!("DATABASE_URL is not set: see compose.yaml, or run with --embedded")
            })?)
        };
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
        let default_timezone = ["ICARUS_TZ", "TZ"].iter().find_map(|key| {
            file.env
                .get(*key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|zone| is_valid_timezone(zone))
                .map(str::to_owned)
        });
        let data_dir: PathBuf = env::var("ICARUS_DATA_DIR")
            .unwrap_or_else(|_| "./data".to_owned())
            .into();
        let env_url = env::var("ICARUS_URL").ok();
        let panel_url = resolve_panel_url(env_url.as_deref(), file.url.as_deref())?;
        Ok(Self {
            database,
            addr: env::var("ICARUS_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned()),
            data_dir: data_dir.clone(),
            data_volume: env::var("ICARUS_DATA_VOLUME")
                .ok()
                .map(|volume| volume.trim().to_owned())
                .filter(|volume| !volume.is_empty()),
            uid: number("ICARUS_UID", 1000)?,
            gid: number("ICARUS_GID", 1000)?,
            pi_image: env::var("ICARUS_PI_IMAGE")
                .unwrap_or_else(|_| format!("icarus-pi:{}", env!("ICARUS_VERSION"))),
            browser_image: env::var("ICARUS_BROWSER_IMAGE")
                .unwrap_or_else(|_| format!("icarus-moli:{}", env!("ICARUS_VERSION"))),
            pi_orphans_own: match env::var("ICARUS_PI_ORPHANS") {
                Ok(mode) if mode.trim() == "all" => false,
                Ok(mode) if mode.trim() == "own" || mode.trim().is_empty() => true,
                Ok(mode) => anyhow::bail!("ICARUS_PI_ORPHANS must be own or all, not {mode}"),
                Err(_) => true,
            },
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
            default_timezone,
            bridge_socket: match env::var("ICARUS_BRIDGE_SOCKET") {
                Ok(path) if path.trim() == "off" => None,
                Ok(path) if !path.trim().is_empty() => Some(PathBuf::from(path.trim())),
                _ => Some(data_dir.join("bridge.sock")),
            },
            telegram_api_base: env::var("ICARUS_TELEGRAM_API_BASE")
                .ok()
                .map(|base| base.trim().trim_end_matches('/').to_owned())
                .filter(|base| !base.is_empty())
                .unwrap_or_else(|| "https://api.telegram.org".to_owned()),
            panel_url,
        })
    }
}

/// The configured external panel address: a non-empty environment value wins over `url` from
/// the file, even when invalid (a typo must not silently fall back). Multiple trailing slashes
/// are dropped; userinfo, queries and fragments are refused because links are appended to it.
fn resolve_panel_url(env: Option<&str>, file: Option<&str>) -> anyhow::Result<Option<String>> {
    let raw = [env, file]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty());
    let Some(raw) = raw else {
        return Ok(None);
    };
    normalize_panel_url(raw)
        .map(Some)
        .ok_or_else(|| anyhow::anyhow!("url must be an absolute http(s) address with a host, no credentials, query or fragment, not `{raw}`"))
}

fn normalize_panel_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let authority = raw.split_once("://")?.1.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    parsed.host_str()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    let path = parsed.path().trim_end_matches('/');
    let mut base = parsed.origin().ascii_serialization();
    if !path.is_empty() {
        base.push_str(path);
    }
    Some(base)
}

/// Whether a string names an IANA time zone the chrono database knows.
pub fn is_valid_timezone(value: &str) -> bool {
    value.trim().parse::<chrono_tz::Tz>().is_ok()
}

/// A number from the environment, or the default when the variable is absent.
fn number(name: &str, default: u32) -> anyhow::Result<u32> {
    match env::var(name) {
        Ok(value) => value
            .trim()
            .parse()
            .with_context(|| format!("{name} must be a number, not {value}")),
        Err(_) => Ok(default),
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
    fn panel_url_is_normalized_and_validated() {
        assert_eq!(
            resolve_panel_url(Some(" https://chat.trousev.pro/// "), None).unwrap(),
            Some("https://chat.trousev.pro".to_owned())
        );
        assert_eq!(
            resolve_panel_url(Some("   "), Some("https://example.com/panel/")).unwrap(),
            Some("https://example.com/panel".to_owned())
        );
        assert_eq!(
            resolve_panel_url(Some("https://chat.trousev.pro"), Some("https://other")).unwrap(),
            Some("https://chat.trousev.pro".to_owned())
        );
        assert_eq!(resolve_panel_url(None, None).unwrap(), None);
        assert_eq!(
            resolve_panel_url(Some("http://localhost:8080/"), None).unwrap(),
            Some("http://localhost:8080".to_owned())
        );
        for bad in [
            "chat.trousev.pro",
            "ftp://chat.trousev.pro",
            "https:///panel",
            "https://user:pass@chat.trousev.pro",
            "https://chat.trousev.pro/?token=x",
            "https://chat.trousev.pro/#tab",
        ] {
            assert!(resolve_panel_url(Some(bad), None).is_err(), "{bad}");
        }
        assert!(
            resolve_panel_url(Some("not a url"), Some("https://chat.trousev.pro")).is_err(),
            "an invalid environment value must not silently fall back to the file"
        );
    }

    #[test]
    fn url_is_read_from_yaml() {
        let file: FileConfig =
            serde_yaml::from_str("url: https://chat.trousev.pro/\npanel: {}\n").unwrap();
        assert_eq!(file.url.as_deref(), Some("https://chat.trousev.pro/"));
    }

    #[test]
    fn missing_panel_keeps_defaults() {
        let file: FileConfig = serde_yaml::from_str("host: 0.0.0.0\n").unwrap();
        assert!(file.panel.user_header.is_none());
        assert!(file.panel.dev_user.is_none());
    }

    #[test]
    fn the_old_global_timezone_is_read_and_validated() {
        let file: FileConfig = serde_yaml::from_str("env:\n  TZ: Europe/Dublin\n").unwrap();
        assert_eq!(
            file.env.get("TZ").and_then(|value| value.as_str()),
            Some("Europe/Dublin")
        );
        assert!(is_valid_timezone("Europe/Dublin"));
        assert!(!is_valid_timezone("Mars/Olympus"));
    }
}
