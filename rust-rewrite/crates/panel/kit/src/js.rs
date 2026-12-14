//! Thin wrappers over the browser APIs the panel touches.

use wasm_bindgen::{JsCast, JsValue};

pub fn window() -> web_sys::Window {
    web_sys::window().expect("no window")
}

pub fn document() -> web_sys::Document {
    window().document().expect("no document")
}

pub fn pathname() -> String {
    window().location().pathname().unwrap_or_default()
}

pub fn search() -> String {
    window().location().search().unwrap_or_default()
}

/// `history.pushState` for the panel's own routes; `replace` overwrites the current entry.
pub fn go(to: &str, replace: bool) {
    let history = window().history().expect("no history");
    if replace {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(to));
    } else {
        let _ = history.push_state_with_url(&JsValue::NULL, "", Some(to));
    }
    // A plugin page navigates with this too; the panel's router listens for `popstate`.
    if let Ok(event) = web_sys::Event::new("popstate") {
        let _ = window().dispatch_event(&event);
    }
}

/// A plugin object changed the panel's items (a title, a new object): the sidebar refetches.
pub fn announce_items_changed() {
    if let Ok(event) = web_sys::CustomEvent::new("icarus:items-changed") {
        let _ = window().dispatch_event(&event);
    }
}

pub fn set_document_lang(lang: &str) {
    if let Some(root) = document().document_element() {
        let _ = root.set_attribute("lang", lang);
    }
}

pub fn set_title(title: &str) {
    document().set_title(title);
}

/// `true` while the viewport is the narrow, drawer layout.
pub fn is_mobile() -> bool {
    window()
        .match_media("(max-width: 860px)")
        .ok()
        .flatten()
        .map(|query| query.matches())
        .unwrap_or(false)
}

type CallbackSlot = std::rc::Rc<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;

pub fn request_animation_frame(callback: impl FnOnce() + 'static) {
    use std::cell::RefCell;
    use std::rc::Rc;
    use wasm_bindgen::prelude::*;

    let slot: CallbackSlot = Rc::new(RefCell::new(Some(Box::new(callback))));
    let handler = Closure::<dyn FnMut()>::new(move || {
        if let Some(callback) = slot.borrow_mut().take() {
            callback();
        }
    });
    if window()
        .request_animation_frame(handler.as_ref().unchecked_ref())
        .is_ok()
    {
        handler.forget();
    }
}

pub fn now_millis() -> i64 {
    js_sys::Date::now() as i64
}

/// `types` of a drag transfer includes the given kind.
pub fn types_include(transfer: &web_sys::DataTransfer, kind: &str) -> bool {
    let types = transfer.types();
    types
        .iter()
        .any(|item| item.as_string().as_deref() == Some(kind))
}

/// A drag leaving a child element is not a drag leaving the container.
pub fn related_target_inside(event: &web_sys::DragEvent) -> bool {
    let Some(current) = event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
    else {
        return false;
    };
    match event
        .related_target()
        .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
    {
        Some(related) => current.contains(Some(&related)),
        None => false,
    }
}

pub fn file_list_to_vec(files: &web_sys::FileList) -> Vec<web_sys::File> {
    let mut list = Vec::new();
    for index in 0..files.length() {
        if let Some(file) = files.get(index) {
            list.push(file);
        }
    }
    list
}

/// `localeCompare` with the panel's sort language: folder and group names are sorted alike.
pub fn locale_compare(left: &str, right: &str, locale: &str) -> std::cmp::Ordering {
    use wasm_bindgen::JsCast;
    let Ok(compare) =
        js_sys::Reflect::get(&JsValue::from_str(""), &JsValue::from_str("localeCompare"))
    else {
        return left.cmp(right);
    };
    let Ok(compare) = compare.dyn_into::<js_sys::Function>() else {
        return left.cmp(right);
    };
    let result = compare.call2(
        &JsValue::from_str(left),
        &JsValue::from_str(right),
        &JsValue::from_str(locale),
    );
    match result.ok().and_then(|value| value.as_f64()) {
        Some(value) if value < 0.0 => std::cmp::Ordering::Less,
        Some(value) if value > 0.0 => std::cmp::Ordering::Greater,
        Some(_) => std::cmp::Ordering::Equal,
        None => left.cmp(right),
    }
}
