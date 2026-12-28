//! Light and dark theme selection, persistence and the root attribute.

const THEME_KEY: &str = "icarus-theme";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Light,
    Dark,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    pub fn is_dark(self) -> bool {
        self == Theme::Dark
    }
}

/// A saved explicit choice wins; otherwise the system preference decides.
pub fn resolve_theme(saved: Option<&str>, prefers_dark: bool) -> Theme {
    match saved {
        Some("dark") => Theme::Dark,
        Some("light") => Theme::Light,
        _ if prefers_dark => Theme::Dark,
        _ => Theme::Light,
    }
}

trait ThemeStorage {
    fn load(&self) -> Option<String>;
    fn save(&self, theme: Theme);
}

struct BrowserStorage;

impl ThemeStorage for BrowserStorage {
    fn load(&self) -> Option<String> {
        web_sys::window()?
            .local_storage()
            .ok()
            .flatten()?
            .get_item(THEME_KEY)
            .ok()
            .flatten()
    }

    fn save(&self, theme: Theme) {
        if let Ok(Some(storage)) = web_sys::window()
            .map(|window| window.local_storage())
            .unwrap_or(Ok(None))
        {
            let _ = storage.set_item(THEME_KEY, theme.as_str());
        }
    }
}

fn initial_theme(storage: &impl ThemeStorage, prefers_dark: bool) -> Theme {
    resolve_theme(storage.load().as_deref(), prefers_dark)
}

fn system_prefers_dark() -> bool {
    web_sys::window()
        .and_then(|window| {
            window
                .match_media("(prefers-color-scheme: dark)")
                .ok()
                .flatten()
        })
        .map(|query| query.matches())
        .unwrap_or(false)
}

fn apply_theme(theme: Theme) {
    if let Some(root) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.document_element())
    {
        let _ = root.set_attribute("data-theme", theme.as_str());
    }
}

/// Applies the saved or system theme without storing an implicit first-visit choice.
pub fn init() -> bool {
    let theme = initial_theme(&BrowserStorage, system_prefers_dark());
    apply_theme(theme);
    theme.is_dark()
}

/// Applies an explicit switch choice and remembers it.
pub fn set_dark(dark: bool) {
    let theme = if dark { Theme::Dark } else { Theme::Light };
    apply_theme(theme);
    BrowserStorage.save(theme);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct RecordingStorage {
        saved: RefCell<Option<String>>,
        writes: RefCell<Vec<Theme>>,
    }

    impl RecordingStorage {
        fn new(saved: Option<&str>) -> Self {
            Self {
                saved: RefCell::new(saved.map(str::to_owned)),
                writes: RefCell::new(Vec::new()),
            }
        }
    }

    impl ThemeStorage for RecordingStorage {
        fn load(&self) -> Option<String> {
            self.saved.borrow().clone()
        }

        fn save(&self, theme: Theme) {
            self.writes.borrow_mut().push(theme);
            *self.saved.borrow_mut() = Some(theme.as_str().to_owned());
        }
    }

    #[test]
    fn a_saved_choice_wins_over_the_system() {
        assert_eq!(resolve_theme(Some("dark"), false), Theme::Dark);
        assert_eq!(resolve_theme(Some("light"), true), Theme::Light);
    }

    #[test]
    fn a_missing_or_invalid_saved_choice_follows_the_system() {
        assert_eq!(resolve_theme(None, true), Theme::Dark);
        assert_eq!(resolve_theme(None, false), Theme::Light);
        assert_eq!(resolve_theme(Some("sepia"), true), Theme::Dark);
        assert_eq!(resolve_theme(Some("sepia"), false), Theme::Light);
    }

    #[test]
    fn first_visit_does_not_persist_the_system_preference() {
        let storage = RecordingStorage::new(None);
        assert_eq!(initial_theme(&storage, true), Theme::Dark);
        assert!(storage.writes.borrow().is_empty());
        assert_eq!(storage.saved.borrow().as_deref(), None);
    }

    #[test]
    fn a_saved_choice_is_used_without_rewriting_storage() {
        let storage = RecordingStorage::new(Some("light"));
        assert_eq!(initial_theme(&storage, true), Theme::Light);
        assert!(storage.writes.borrow().is_empty());
    }

    #[test]
    fn explicit_choices_are_saved() {
        let storage = RecordingStorage::new(None);
        storage.save(Theme::Dark);
        assert_eq!(storage.saved.borrow().as_deref(), Some("dark"));
        assert_eq!(*storage.writes.borrow(), vec![Theme::Dark]);
    }
}
