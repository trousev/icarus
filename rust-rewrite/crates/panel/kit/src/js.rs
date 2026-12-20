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

/// Keep the keyboard-selected command row inside the palette's scroll box.
pub fn scroll_into_view(id: &str) {
    let _ = js_sys::eval(&format!(
        "document.getElementById('{id}')?.scrollIntoView({{block:'nearest'}})"
    ));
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

/// The browser's IANA time zone, when it exposes one (`Intl.DateTimeFormat().resolvedOptions()`).
pub fn browser_timezone() -> Option<String> {
    const SCRIPT: &str = r#"(() => {
        try {
            const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
            return typeof zone === "string" && zone ? zone : "";
        } catch (_) {
            return "";
        }
    })()"#;
    js_sys::eval(SCRIPT)
        .ok()?
        .as_string()
        .filter(|zone| !zone.is_empty())
}

/// Every IANA zone this browser knows, without duplicates; empty when unsupported.
pub fn timezone_choices() -> Vec<String> {
    const SCRIPT: &str = r#"(() => {
        try {
            const list = typeof Intl.supportedValuesOf === "function"
                ? Intl.supportedValuesOf("timeZone")
                : [];
            return JSON.stringify(Array.isArray(list) ? list : []);
        } catch (_) {
            return "[]";
        }
    })()"#;
    js_sys::eval(SCRIPT)
        .ok()
        .and_then(|value| value.as_string())
        .and_then(|json| serde_json::from_str::<Vec<String>>(&json).ok())
        .unwrap_or_default()
}

/// Whether the browser accepts this zone name.
pub fn timezone_valid(zone: &str) -> bool {
    let function = js_sys::Function::new_with_args(
        "zone",
        r#"try { new Intl.DateTimeFormat("en-US", { timeZone: zone }); return true; }
           catch (_) { return false; }"#,
    );
    function
        .call1(&JsValue::NULL, &JsValue::from_str(zone))
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// `UTC+01:00` for the zone at the current moment; DST is the browser's business.
pub fn timezone_offset(zone: &str) -> String {
    let function = js_sys::Function::new_with_args(
        "zone",
        r#"try {
            const parts = new Intl.DateTimeFormat("en-US", {
                timeZone: zone,
                timeZoneName: "longOffset",
            }).formatToParts(new Date());
            const name = (parts.find((part) => part.type === "timeZoneName") || {}).value || "GMT";
            const offset = name.replace(/^GMT/, "");
            return offset === "" ? "+00:00" : offset;
        } catch (_) {
            return "+00:00";
        }"#,
    );
    function
        .call1(&JsValue::NULL, &JsValue::from_str(zone))
        .ok()
        .and_then(|value| value.as_string())
        .map(|offset| format!("UTC{offset}"))
        .unwrap_or_else(|| "UTC+00:00".to_owned())
}

/// The current date and time in `zone`, formatted for the panel language.
pub fn timezone_preview(zone: &str, locale: &str, now_ms: f64) -> String {
    let function = js_sys::Function::new_with_args(
        "zone, locale, ms",
        r#"try {
            return new Intl.DateTimeFormat(locale, {
                timeZone: zone,
                weekday: "long",
                day: "numeric",
                month: "long",
                year: "numeric",
                hour: "2-digit",
                minute: "2-digit",
                hourCycle: "h23",
            }).format(new Date(ms));
        } catch (_) {
            return "";
        }"#,
    );
    function
        .call3(
            &JsValue::NULL,
            &JsValue::from_str(zone),
            &JsValue::from_str(locale),
            &JsValue::from_f64(now_ms),
        )
        .ok()
        .and_then(|value| value.as_string())
        .unwrap_or_default()
}

/// Local images in a markdown block without a lightbox stay plain images instead of dead buttons.
pub fn make_local_images_static(root: &web_sys::Element) {
    const SCRIPT: &str = r#"(function(root) {
        if (!root) return;
        root.querySelectorAll('button.msg-md-image').forEach((button) => {
            const parent = button.parentNode;
            if (!parent) return;
            while (button.firstChild) parent.insertBefore(button.firstChild, button);
            parent.removeChild(button);
        });
    })(root)"#;
    thread_local! {
        static STATICIZE: std::cell::RefCell<Option<js_sys::Function>> =
            const { std::cell::RefCell::new(None) };
    }
    let function = STATICIZE.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| js_sys::Function::new_with_args("root", SCRIPT))
            .clone()
    });
    let _ = function.call1(&JsValue::NULL, root.as_ref());
}

/// Validate and decorate local-file cards and local images inside a rendered markdown block:
/// fetch metadata for each path, fill the size/type, turn non-raster image references into
/// download cards and replace missing/forbidden/broken targets with an unavailable chip.
pub fn decorate_local_files(root: &web_sys::Element, labels: &serde_json::Value) {
    const SCRIPT: &str = r#"(function(root, labels) {
        if (!root) return;
        const cache = window.__icarusLocalFileCache || (window.__icarusLocalFileCache = new Map());
        const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
        const fileIcon = '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/></svg>';
        const formatBytes = (bytes) => {
            let value = Number(bytes) || 0;
            let index = 0;
            while (value >= 1024 && index < 3) { value /= 1024; index += 1; }
            const digits = value < 10 ? 1 : 0;
            let number;
            try {
                number = new Intl.NumberFormat(labels.lang === 'ru' ? 'ru-RU' : 'en-US', {
                    minimumFractionDigits: digits,
                    maximumFractionDigits: digits,
                }).format(value);
            } catch (_) {
                number = value.toFixed(digits);
            }
            return number + ' ' + (labels.units[index] || 'B');
        };
        const meta = (path) => {
            if (cache.has(path)) return cache.get(path);
            const promise = fetch('/api/chat/file/meta?path=' + encodeURIComponent(path))
                .then((response) => response.ok ? response.json() : null)
                .catch(() => null);
            cache.set(path, promise);
            return promise;
        };
        const unavailable = (name) =>
            '<span class="msg-file-card is-unavailable" role="status">'
            + '<span class="msg-file-ic" aria-hidden="true">' + fileIcon + '</span>'
            + '<span class="msg-file-main"><span class="msg-file-name">' + esc(name) + '</span>'
            + '<span class="msg-file-meta">' + esc(labels.unavailable) + '</span></span></span>';
        const updateCard = (slot, info, name) => {
            const card = slot.querySelector('.msg-file-card');
            if (!card) return;
            const active = !!info.active;
            if (active) card.classList.add('is-active');
            const size = card.querySelector('.msg-file-size');
            if (size) size.textContent = formatBytes(info.size);
            const note = card.querySelector('.msg-file-note');
            if (note) {
                if (active) {
                    note.hidden = false;
                    note.textContent = labels.activeFile;
                } else {
                    note.hidden = true;
                    note.textContent = '';
                }
            }
            const fileName = card.querySelector('.msg-file-name');
            if (fileName && !fileName.textContent) fileName.textContent = info.name || name;
        };
        root.querySelectorAll('[data-local-file]').forEach((slot) => {
            if (slot.dataset.localDecorated === '1') return;
            slot.dataset.localDecorated = '1';
            const path = slot.dataset.path || '';
            const name = slot.dataset.name || 'file';
            meta(path).then((info) => {
                if (!info) {
                    slot.innerHTML = unavailable(name);
                    slot.classList.add('is-unavailable');
                    return;
                }
                updateCard(slot, info, name);
            });
        });
        root.querySelectorAll('[data-local-media]').forEach((wrap) => {
            if (wrap.dataset.localDecorated === '1') return;
            wrap.dataset.localDecorated = '1';
            const path = wrap.dataset.path || '';
            const name = wrap.dataset.name || 'image';
            const img = wrap.querySelector('img');
            const fail = () => {
                if (wrap.dataset.failed === '1' || wrap.classList.contains('is-file')) return;
                wrap.dataset.failed = '1';
                wrap.classList.add('is-unavailable');
                wrap.innerHTML = unavailable(name);
            };
            if (img) {
                if (img.complete && img.naturalWidth > 0) wrap.classList.add('is-ready');
                img.addEventListener('load', () => wrap.classList.add('is-ready'));
                img.addEventListener('error', fail);
            }
            meta(path).then((info) => {
                if (wrap.dataset.failed === '1') return;
                if (!info) { fail(); return; }
                if (info.kind === 'image' && !info.active) return;
                wrap.classList.add('is-file');
                const fallback = wrap.querySelector('.msg-local-media-fallback');
                if (!fallback) return;
                fallback.hidden = false;
                updateCard(fallback, info, name);
            });
        });
    })(root, labels)"#;
    let Ok(labels) = js_sys::JSON::parse(&labels.to_string()) else {
        return;
    };
    thread_local! {
        static DECORATE: std::cell::RefCell<Option<js_sys::Function>> =
            const { std::cell::RefCell::new(None) };
    }
    let function = DECORATE.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| js_sys::Function::new_with_args("root, labels", SCRIPT))
            .clone()
    });
    let _ = function.call2(&JsValue::NULL, root.as_ref(), &labels);
}
