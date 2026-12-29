//! Small values shown on more than one screen: the avatar initials and the role's name.

use crate::i18n::tr;

/// The initials of a name, for the avatar circle; `?` when the name is empty.
pub fn initials(name: &str) -> String {
    let letters: String = name
        .split_whitespace()
        .take(2)
        .filter_map(|part| part.chars().next())
        .collect();
    let letters = letters.to_uppercase();
    if letters.is_empty() {
        "?".to_owned()
    } else {
        letters
    }
}

/// The role as the settings and the admin screen name it.
pub fn role_label(role: &str) -> String {
    match role {
        "admin" => tr("Administrator"),
        "user" => tr("User"),
        _ => tr("Guest"),
    }
}
