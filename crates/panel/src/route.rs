// Panel URLs: the address bar names the open screen, so a reload or a shared link lands on the
// same chat, settings section or admin list instead of the welcome screen.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsSection {
    Personal,
    Security,
    /// The administrator's service diagnostics.
    Service,
    /// The administrator's service limits.
    ServiceSettings,
}

impl SettingsSection {
    pub fn path(self) -> &'static str {
        match self {
            SettingsSection::Personal => "/settings/personal",
            SettingsSection::Security => "/settings/security",
            SettingsSection::Service => "/settings/service",
            SettingsSection::ServiceSettings => "/settings/service-settings",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Route {
    Chat {
        chat_id: Option<String>,
        /// The new-chat screen was opened as a private conversation.
        private: bool,
    },
    Settings {
        section: SettingsSection,
    },
    Admin,
    Providers,
    /// The administrator's plugin switches.
    Plugins,
    /// The administrator's background jobs and their logs.
    Maintenance,
    /// A plugin's own page: `/plugins/{plugin}/{page}`.
    PluginPage {
        plugin: String,
        page: String,
    },
    /// An object in the left panel that is not a chat: `/objects/{id}`.
    Object {
        id: String,
    },
    Unknown,
}

/// `/` and `/chats` are the new chat screen, `/chats/private` starts a private one and
/// `/chats/{id}` opens an existing chat.
pub const NEW_CHAT_PATH: &str = "/chats";
pub const NEW_PRIVATE_CHAT_PATH: &str = "/chats/private";
pub const ADMIN_PATH: &str = "/admin";
pub const PROVIDERS_PATH: &str = "/providers";
pub const PLUGINS_PATH: &str = "/plugins";
pub const MAINTENANCE_PATH: &str = "/maintenance";

pub fn plugin_page_path(plugin: &str, page: &str) -> String {
    format!("/plugins/{plugin}/{page}")
}

pub fn chat_path(id: &str) -> String {
    format!("/chats/{id}")
}

pub fn object_path(id: &str) -> String {
    format!("/objects/{id}")
}

pub fn settings_path(section: SettingsSection) -> &'static str {
    section.path()
}

pub fn parse(pathname: &str) -> Route {
    if pathname == "/" || pathname == NEW_CHAT_PATH {
        return Route::Chat {
            chat_id: None,
            private: false,
        };
    }
    if pathname == NEW_PRIVATE_CHAT_PATH {
        return Route::Chat {
            chat_id: None,
            private: true,
        };
    }
    if pathname == ADMIN_PATH {
        return Route::Admin;
    }
    if pathname == PROVIDERS_PATH {
        return Route::Providers;
    }
    if pathname == PLUGINS_PATH {
        return Route::Plugins;
    }
    if pathname == MAINTENANCE_PATH {
        return Route::Maintenance;
    }
    if let Some(rest) = pathname.strip_prefix("/plugins/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if let [plugin, page] = parts.as_slice() {
            if !plugin.is_empty() && !page.is_empty() {
                return Route::PluginPage {
                    plugin: (*plugin).to_owned(),
                    page: (*page).to_owned(),
                };
            }
        }
    }
    if pathname == "/settings" || pathname == settings_path(SettingsSection::Personal) {
        return Route::Settings {
            section: SettingsSection::Personal,
        };
    }
    if pathname == settings_path(SettingsSection::Security) {
        return Route::Settings {
            section: SettingsSection::Security,
        };
    }
    if pathname == settings_path(SettingsSection::Service) {
        return Route::Settings {
            section: SettingsSection::Service,
        };
    }
    if pathname == settings_path(SettingsSection::ServiceSettings) {
        return Route::Settings {
            section: SettingsSection::ServiceSettings,
        };
    }
    if let Some(id) = pathname.strip_prefix("/objects/") {
        if !id.is_empty() && !id.contains('/') {
            return Route::Object { id: id.to_owned() };
        }
    }
    if let Some(id) = pathname.strip_prefix("/chats/") {
        if !id.is_empty() && !id.contains('/') {
            return Route::Chat {
                chat_id: Some(id.to_owned()),
                private: false,
            };
        }
    }
    Route::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_name_their_screens() {
        assert_eq!(
            parse("/"),
            Route::Chat {
                chat_id: None,
                private: false
            }
        );
        assert_eq!(
            parse("/chats"),
            Route::Chat {
                chat_id: None,
                private: false
            }
        );
        assert_eq!(
            parse(NEW_PRIVATE_CHAT_PATH),
            Route::Chat {
                chat_id: None,
                private: true
            }
        );
        assert_eq!(
            parse("/chats/abc"),
            Route::Chat {
                chat_id: Some("abc".to_owned()),
                private: false
            }
        );
        assert_eq!(parse("/admin"), Route::Admin);
        assert_eq!(parse("/providers"), Route::Providers);
        assert_eq!(parse("/maintenance"), Route::Maintenance);
        assert_eq!(
            parse("/settings"),
            Route::Settings {
                section: SettingsSection::Personal
            }
        );
        assert_eq!(
            parse("/settings/security"),
            Route::Settings {
                section: SettingsSection::Security
            }
        );
        assert_eq!(
            parse("/settings/service"),
            Route::Settings {
                section: SettingsSection::Service
            }
        );
        assert_eq!(
            parse("/settings/service-settings"),
            Route::Settings {
                section: SettingsSection::ServiceSettings
            }
        );
    }

    #[test]
    fn plugin_paths_name_a_plugin_page() {
        assert_eq!(parse("/plugins"), Route::Plugins);
        assert_eq!(
            parse(&plugin_page_path("personas", "personas")),
            Route::PluginPage {
                plugin: "personas".to_owned(),
                page: "personas".to_owned()
            }
        );
        assert_eq!(parse("/plugins/personas"), Route::Unknown);
        assert_eq!(parse("/plugins/personas/a/b"), Route::Unknown);
    }

    #[test]
    fn unknown_and_malformed_paths_are_unknown() {
        assert_eq!(parse("/nope"), Route::Unknown);
        assert_eq!(parse("/chats/"), Route::Unknown);
        assert_eq!(parse("/chats/a/b"), Route::Unknown);
        assert_eq!(parse("/settings/other"), Route::Unknown);
    }

    #[test]
    fn object_paths_round_trip() {
        assert_eq!(object_path("42"), "/objects/42");
        assert_eq!(
            parse(&object_path("42")),
            Route::Object {
                id: "42".to_owned()
            }
        );
    }

    #[test]
    fn chat_paths_round_trip() {
        assert_eq!(chat_path("42"), "/chats/42");
        assert_eq!(
            parse(&chat_path("42")),
            Route::Chat {
                chat_id: Some("42".to_owned()),
                private: false
            }
        );
    }
}
