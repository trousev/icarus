//! Panel localization: the messages are English strings in the code — `tr("New chat")` — and
//! `locales/<language>.json` maps them to a language. English is the source, so it needs no file
//! and a missing translation falls back to the English text.

use std::cell::RefCell;
use std::collections::HashMap;

use leptos::prelude::{Get, GetUntracked, RwSignal, Set};
use leptos::reactive::graph::Observer;
use wasm_bindgen::JsValue;

/// Every language the panel can show; the service accepts the same list as `ui_language`.
pub use icarus_core::{is_locale, LANGUAGES};

thread_local! {
    static LOCALE: RefCell<Option<RwSignal<String>>> = const { RefCell::new(None) };
}

static CATALOG: std::sync::RwLock<Option<HashMap<String, serde_json::Value>>> =
    std::sync::RwLock::new(None);

/// The one catalog, handed over by the panel (its `locales/ru.json`) before the first render.
/// Loading it again replaces it, which is what a test wants and production never does.
pub fn load(json: &str) {
    let catalog = serde_json::from_str(json).unwrap_or_default();
    *CATALOG.write().unwrap_or_else(|poison| poison.into_inner()) = Some(catalog);
}

/// Installs the language for this load; the app calls it once, before the first render.
pub fn init() -> RwSignal<String> {
    let language = pick_locale();
    let signal = RwSignal::new(language.clone());
    LOCALE.with(|slot| *slot.borrow_mut() = Some(signal));
    apply(&language);
    signal
}

pub fn set_locale(language: &str) {
    if !is_locale(language) {
        return;
    }
    LOCALE.with(|slot| {
        if let Some(signal) = *slot.borrow() {
            signal.set(language.to_owned());
        }
    });
    apply(language);
}

fn apply(language: &str) {
    crate::js::set_document_lang(language);
    crate::js::set_title(&tr("Icarus — chat"));
}

/// `?lang=` pins the language for this load and beats the saved profile.
pub fn has_locale_override() -> bool {
    crate::js::search().contains("lang=")
}

/// The language: a tracked read where something can be notified (a `view!` closure, an effect),
/// an untracked one otherwise — `tr()` is called from event handlers and async code too, where
/// subscribing would only make Leptos warn about a read outside a tracking context.
pub fn current() -> String {
    let Some(signal) = LOCALE.with(|slot| *slot.borrow()) else {
        return "ru".to_owned();
    };
    if Observer::get().is_some() {
        signal.get()
    } else {
        signal.get_untracked()
    }
}

/// A message by its English text: `tr("Download {name}")` with a parameter map.
pub fn tr(source: &str) -> String {
    translate(&current(), source).unwrap_or_else(|| source.to_owned())
}

/// A message with `{name}` placeholders filled in.
pub fn trp(source: &str, params: &[(&str, &str)]) -> String {
    interpolate(&tr(source), params)
}

/// A plural message: `trn("{count} member", "{count} members", count)`.
pub fn trn(one: &str, other: &str, count: usize) -> String {
    trn_for(&current(), one, other, count)
}

/// A plural message in an explicit language. English always uses the source templates, even
/// when a catalog is loaded; `{count}` is grouped for the language (a non-breaking space in
/// Russian, a comma in English).
fn trn_for(language: &str, one: &str, other: &str, count: usize) -> String {
    let fallback = || {
        if count == 1 {
            one.to_owned()
        } else {
            other.to_owned()
        }
    };
    let template = if language == "en" {
        fallback()
    } else {
        catalog_entry(one)
            .and_then(|value| {
                value.as_object().and_then(|forms| {
                    let key = plural_form(language, count);
                    forms
                        .get(key)
                        .and_then(|form| form.as_str())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_else(fallback)
    };
    let count_text = format_count(count, language);
    interpolate(&template, &[("count", &count_text)])
}

/// Group an integer's thousands for the interface language.
fn format_count(value: usize, language: &str) -> String {
    group_digits(&value.to_string(), language)
}

fn group_digits(integer: &str, language: &str) -> String {
    let mut grouped = String::new();
    let digits_only: Vec<char> = integer.chars().filter(|c| c.is_ascii_digit()).collect();
    for (index, digit) in digits_only.iter().enumerate() {
        if index > 0 && (digits_only.len() - index).is_multiple_of(3) {
            grouped.push(if language == "ru" { '\u{a0}' } else { ',' });
        }
        grouped.push(*digit);
    }
    grouped
}

fn translate(language: &str, source: &str) -> Option<String> {
    if language == "en" {
        return None;
    }
    catalog_entry(source)?
        .as_str()
        .map(|message| message.to_owned())
}

fn catalog_entry(key: &str) -> Option<serde_json::Value> {
    CATALOG
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()?
        .get(key)
        .cloned()
}

fn interpolate(template: &str, params: &[(&str, &str)]) -> String {
    let mut result = template.to_owned();
    for (name, value) in params {
        result = result.replace(&format!("{{{name}}}"), value);
    }
    result
}

/// The CLDR plural category of `ru` for a count.
fn plural_form(language: &str, count: usize) -> &'static str {
    if language != "ru" {
        return if count == 1 { "one" } else { "other" };
    }
    let modulo10 = count % 10;
    let modulo100 = count % 100;
    if modulo10 == 1 && modulo100 != 11 {
        "one"
    } else if (2..=4).contains(&modulo10) && !(12..=14).contains(&modulo100) {
        "few"
    } else {
        "many"
    }
}

/// Time in the locale's format: 24-hour or 12-hour, whichever the language uses.
pub fn format_time(ts: i64) -> String {
    let date = js_sys::Date::new(&JsValue::from_f64(ts as f64));
    let hours = date.get_hours();
    let minutes = date.get_minutes();
    if current() == "en" {
        let suffix = if hours < 12 { "AM" } else { "PM" };
        let hour = match hours % 12 {
            0 => 12,
            hour => hour,
        };
        format!("{hour}:{minutes:02} {suffix}")
    } else {
        format!("{hours:02}:{minutes:02}")
    }
}

fn unit_name(index: usize) -> String {
    match index {
        0 => tr("B"),
        1 => tr("KB"),
        2 => tr("MB"),
        _ => tr("GB"),
    }
}

/// File size: units come from the dictionary, the number is formatted for the locale.
pub fn format_bytes(bytes: i64) -> String {
    let mut value = bytes as f64;
    let mut index = 0;
    while value >= 1024.0 && index < 3 {
        value /= 1024.0;
        index += 1;
    }
    let digits = if value < 10.0 { 1 } else { 0 };
    let number = number_format(value, digits);
    format!("{number} {}", unit_name(index))
}

fn number_format(value: f64, digits: u32) -> String {
    number_format_for(&current(), value, digits)
}

fn number_format_for(language: &str, value: f64, digits: u32) -> String {
    let factor = 10f64.powi(digits as i32);
    let rounded = (value * factor).round() / factor;
    let text = format!("{:.*}", digits as usize, rounded);
    let (integer, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let grouped = group_digits(integer, language);
    if fraction.is_empty() {
        grouped
    } else if language == "ru" {
        format!("{grouped},{fraction}")
    } else {
        format!("{grouped}.{fraction}")
    }
}

fn pick_locale() -> String {
    let tag = query_param("lang").unwrap_or_else(|| {
        crate::js::window()
            .navigator()
            .language()
            .unwrap_or_default()
    });
    let tag = tag.to_lowercase();
    LANGUAGES
        .iter()
        .find(|code| tag.starts_with(*code))
        .map(|code| (*code).to_owned())
        .unwrap_or_else(|| "ru".to_owned())
}

fn query_param(name: &str) -> Option<String> {
    let search = crate::js::search();
    let query = web_sys::UrlSearchParams::new_with_str(&search).ok()?;
    query.get(name)
}

#[cfg(test)]
mod tests {
    use super::{interpolate, load, plural_form, tr, trn, trn_for};

    /// The panel hands the real catalog over at startup; the tests bring their own.
    const TEST_CATALOG: &str = r#"{
        "New chat": "[new chat]",
        "{count} tool": {"one": "{count} tool/one", "few": "{count} tool/few", "many": "{count} tool/many"},
        "{count} character": {
            "one": "{count} \u0441\u0438\u043c\u0432\u043e\u043b",
            "few": "{count} \u0441\u0438\u043c\u0432\u043e\u043b\u0430",
            "many": "{count} \u0441\u0438\u043c\u0432\u043e\u043b\u043e\u0432",
            "other": "{count} \u0441\u0438\u043c\u0432\u043e\u043b\u0430"
        },
        "Icarus — chat": "[icarus chat]"
    }"#;

    fn catalog() -> serde_json::Value {
        load(TEST_CATALOG);
        serde_json::from_str(TEST_CATALOG).expect("the test catalog is JSON")
    }

    #[test]
    fn english_is_the_source_and_russian_comes_from_the_catalog() {
        let catalog = catalog();
        assert_eq!(tr("New chat"), catalog["New chat"].as_str().unwrap());
        let missing = String::from("a message the catalog does not know");
        assert_eq!(tr(&missing), missing);
    }

    #[test]
    fn placeholders_are_filled() {
        assert_eq!(
            interpolate("Download {name}", &[("name", "a.txt")]),
            "Download a.txt"
        );
    }

    #[test]
    fn russian_plurals_follow_the_cldr_rule() {
        assert_eq!(plural_form("ru", 1), "one");
        assert_eq!(plural_form("ru", 3), "few");
        assert_eq!(plural_form("ru", 11), "many");
        assert_eq!(plural_form("ru", 21), "one");
        assert_eq!(plural_form("en", 2), "other");
    }

    #[test]
    fn plurals_pick_a_form_from_the_catalog() {
        let catalog = catalog();
        let forms = &catalog["{count} tool"];
        for (count, form) in [(1, "one"), (3, "few"), (5, "many")] {
            let expected = interpolate(
                forms[form].as_str().unwrap(),
                &[("count", &count.to_string())],
            );
            assert_eq!(trn("{count} tool", "{count} tools", count), expected);
        }
    }

    #[test]
    fn english_plurals_bypass_the_catalog_and_group_counts() {
        catalog();
        assert_eq!(
            trn_for("en", "{count} character", "{count} characters", 1),
            "1 character"
        );
        assert_eq!(
            trn_for("en", "{count} character", "{count} characters", 12480),
            "12,480 characters"
        );
        assert_eq!(
            trn_for("ru", "{count} character", "{count} characters", 1),
            "1 \u{0441}\u{0438}\u{043c}\u{0432}\u{043e}\u{043b}"
        );
        assert_eq!(
            trn_for("ru", "{count} character", "{count} characters", 12480),
            "12\u{a0}480 \u{0441}\u{0438}\u{043c}\u{0432}\u{043e}\u{043b}\u{043e}\u{0432}"
        );
        assert_eq!(
            trn_for("ru", "{count} character", "{count} characters", 21),
            "21 \u{0441}\u{0438}\u{043c}\u{0432}\u{043e}\u{043b}"
        );
    }
}
