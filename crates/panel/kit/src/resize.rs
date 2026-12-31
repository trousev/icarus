//! Shared side-panel resizing: a drag handle that persists the chosen width per panel.

use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::PointerEvent;

const STORAGE_PREFIX: &str = "icarus-panel-width:";
const MAIN_RESERVE: f64 = 360.0;

/// Which side of the handle the resized panel sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelSide {
    /// The panel is left of the handle; dragging right widens it (the sidebar).
    Left,
    /// The panel is right of the handle; dragging left widens it (files, chat, history).
    Right,
}

pub fn clamp_panel_width(width: f64, min: f64, max: f64) -> f64 {
    if !width.is_finite() {
        return min;
    }
    width.max(min).min(max)
}

pub fn resized_width(start: f64, delta_x: f64, side: PanelSide, min: f64, max: f64) -> f64 {
    let raw = match side {
        PanelSide::Left => start + delta_x,
        PanelSide::Right => start - delta_x,
    };
    clamp_panel_width(raw, min, max)
}

pub fn panel_storage_key(name: &str) -> String {
    format!("{STORAGE_PREFIX}{name}")
}

pub fn load_panel_width(key: &str) -> Option<f64> {
    let storage = web_sys::window()?.local_storage().ok().flatten()?;
    storage
        .get_item(key)
        .ok()
        .flatten()?
        .trim()
        .parse::<f64>()
        .ok()
}

pub fn save_panel_width(key: &str, width: Option<f64>) {
    let Some(storage) = web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    else {
        return;
    };
    match width {
        Some(value) => {
            let _ = storage.set_item(key, &format!("{value:.0}"));
        }
        None => {
            let _ = storage.remove_item(key);
        }
    }
}

/// The widest a panel may get inside `available` space while leaving room for the main pane.
pub fn fit_panel_width(available: f64, min: f64, max: f64, reserve: f64) -> f64 {
    if !available.is_finite() || !reserve.is_finite() {
        return max;
    }
    max.min((available - reserve).max(min))
}

fn effective_max(apply_to: &str, side: PanelSide, min: f64, max: f64) -> f64 {
    let Some(available) = target_element(apply_to).and_then(|element| {
        let container = match side {
            PanelSide::Left => element,
            PanelSide::Right => element
                .parent_element()?
                .dyn_into::<web_sys::HtmlElement>()
                .ok()?,
        };
        let width = container.get_bounding_client_rect().width();
        (width > 0.0).then_some(width)
    }) else {
        return max;
    };
    fit_panel_width(available, min, max, MAIN_RESERVE)
}

fn target_element(id: &str) -> Option<web_sys::HtmlElement> {
    crate::js::document()
        .get_element_by_id(id)?
        .dyn_into::<web_sys::HtmlElement>()
        .ok()
}

fn measure_panel(id: &str) -> Option<f64> {
    let width = crate::js::document()
        .get_element_by_id(id)?
        .get_bounding_client_rect()
        .width();
    (width > 0.0).then_some(width)
}

fn apply_width(apply_to: &str, property: &str, width: Option<f64>) {
    let Some(element) = target_element(apply_to) else {
        return;
    };
    let style = element.style();
    match width {
        Some(value) => {
            let _ = style.set_property(property, &format!("{value:.0}px"));
        }
        None => {
            let _ = style.remove_property(property);
        }
    }
}

fn reset_panel(
    storage_key: &str,
    apply_to: &str,
    property: &str,
    measure_id: &str,
    side: PanelSide,
    default_width: f64,
    width: RwSignal<Option<f64>>,
) {
    save_panel_width(storage_key, None);
    apply_width(apply_to, property, None);
    let fallback = match side {
        PanelSide::Left => Some(default_width),
        PanelSide::Right => measure_panel(measure_id),
    };
    width.set(fallback);
}

fn set_body_resizing(active: bool) {
    let Some(body) = crate::js::document().body() else {
        return;
    };
    let _ = body
        .class_list()
        .toggle_with_force("panel-resizing", active);
}

#[derive(Clone, Copy)]
struct DragState {
    pointer_id: i32,
    start_x: f64,
    start_width: f64,
}

/// A thin vertical drag handle for a side panel. Drag with the pointer, use the arrow keys
/// (Shift for larger steps), or double-click/Home to restore the default width.
#[component]
pub fn PanelResizer(
    /// Element whose CSS custom property receives the width.
    #[prop(into)]
    apply_to: String,
    /// Element whose rendered width is measured; defaults to `apply_to`.
    #[prop(optional, into)]
    measure: Option<String>,
    /// CSS custom property written on `apply_to`.
    #[prop(into)]
    property: String,
    side: PanelSide,
    /// Stable suffix of the localStorage key.
    #[prop(into)]
    storage_key: String,
    min: f64,
    max: f64,
    default_width: f64,
    /// The handle's accessible name, localized by the caller.
    label: Signal<String>,
    #[prop(optional)] class: Option<&'static str>,
) -> impl IntoView {
    let key = panel_storage_key(&storage_key);
    let stored = load_panel_width(&key);
    let width = RwSignal::new(None::<f64>);
    let dragging = RwSignal::new(false);
    let drag = RwSignal::new(None::<DragState>);
    let measure_id = measure.unwrap_or_else(|| apply_to.clone());

    {
        let apply_to = apply_to.clone();
        let measure_id = measure_id.clone();
        let property = property.clone();
        let key = key.clone();
        Effect::new(move |_| {
            if let Some(value) = stored {
                let max = effective_max(&apply_to, side, min, max);
                let clamped = clamp_panel_width(value, min, max);
                width.set(Some(clamped));
                apply_width(&apply_to, &property, Some(clamped));
                if (clamped - value).abs() > 0.5 {
                    save_panel_width(&key, Some(clamped));
                }
            } else if let Some(measured) = measure_panel(&measure_id) {
                width.set(Some(measured));
            }
        });
    }

    {
        on_cleanup(move || {
            if drag.get_untracked().is_some() {
                drag.set(None);
                set_body_resizing(false);
            }
        });
    }

    let start_drag = {
        let measure_id = measure_id.clone();
        move |event: PointerEvent| {
            if event.button() != 0 || drag.get_untracked().is_some() {
                return;
            }
            event.prevent_default();
            let start_width = measure_panel(&measure_id)
                .or_else(|| width.get_untracked())
                .unwrap_or(default_width);
            if let Some(target) = event
                .current_target()
                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            {
                let _ = target.set_pointer_capture(event.pointer_id());
                if let Some(handle) = target.dyn_ref::<web_sys::HtmlElement>() {
                    let _ = handle.focus();
                }
            }
            set_body_resizing(true);
            dragging.set(true);
            drag.set(Some(DragState {
                pointer_id: event.pointer_id(),
                start_x: f64::from(event.client_x()),
                start_width,
            }));
        }
    };

    let move_drag = {
        let apply_to = apply_to.clone();
        let property = property.clone();
        move |event: PointerEvent| {
            let Some(state) = drag.get_untracked() else {
                return;
            };
            if state.pointer_id != event.pointer_id() {
                return;
            }
            event.prevent_default();
            let delta = f64::from(event.client_x()) - state.start_x;
            let max = effective_max(&apply_to, side, min, max);
            let next = resized_width(state.start_width, delta, side, min, max);
            width.set(Some(next));
            apply_width(&apply_to, &property, Some(next));
        }
    };

    let finish_drag = {
        let key = key.clone();
        move |event: PointerEvent| {
            let Some(state) = drag.get_untracked() else {
                return;
            };
            if state.pointer_id != event.pointer_id() {
                return;
            }
            drag.set(None);
            if let Some(target) = event
                .current_target()
                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            {
                let _ = target.release_pointer_capture(event.pointer_id());
            }
            set_body_resizing(false);
            dragging.set(false);
            if let Some(value) = width.get_untracked() {
                save_panel_width(&key, Some(value));
            }
        }
    };

    let on_keydown = {
        let key = key.clone();
        let apply_to = apply_to.clone();
        let property = property.clone();
        let measure_id = measure_id.clone();
        move |event: web_sys::KeyboardEvent| {
            if event.alt_key() || event.ctrl_key() || event.meta_key() {
                return;
            }
            match event.key().as_str() {
                "ArrowLeft" | "ArrowRight" => {
                    let direction = if event.key() == "ArrowRight" {
                        1.0
                    } else {
                        -1.0
                    };
                    let grow = match side {
                        PanelSide::Left => direction,
                        PanelSide::Right => -direction,
                    };
                    let step = if event.shift_key() { 64.0 } else { 16.0 };
                    let start = measure_panel(&measure_id)
                        .or_else(|| width.get_untracked())
                        .unwrap_or(default_width);
                    let max = effective_max(&apply_to, side, min, max);
                    let next = clamp_panel_width(start + grow * step, min, max);
                    event.prevent_default();
                    width.set(Some(next));
                    apply_width(&apply_to, &property, Some(next));
                    save_panel_width(&key, Some(next));
                }
                "Home" => {
                    event.prevent_default();
                    reset_panel(
                        &key,
                        &apply_to,
                        &property,
                        &measure_id,
                        side,
                        default_width,
                        width,
                    );
                }
                _ => {}
            }
        }
    };

    let on_dblclick = {
        let key = key.clone();
        let apply_to = apply_to.clone();
        let property = property.clone();
        let measure_id = measure_id.clone();
        move |_| {
            reset_panel(
                &key,
                &apply_to,
                &property,
                &measure_id,
                side,
                default_width,
                width,
            )
        }
    };

    view! {
        <div
            class=move || {
                let mut name = String::from("panel-resizer");
                if let Some(extra) = class {
                    if !extra.is_empty() {
                        name.push(' ');
                        name.push_str(extra);
                    }
                }
                if dragging.get() {
                    name.push_str(" is-dragging");
                }
                name
            }
            role="separator"
            aria-orientation="vertical"
            aria-label=move || label.get()
            aria-valuemin=format!("{min:.0}")
            aria-valuemax=move || {
                let _ = width.get();
                format!("{:.0}", effective_max(&apply_to, side, min, max))
            }
            aria-valuenow=move || width.get().unwrap_or(default_width).round().to_string()
            tabindex="0"
            on:pointerdown=start_drag
            on:pointermove=move_drag
            on:pointerup=finish_drag.clone()
            on:pointercancel=finish_drag.clone()
            on:lostpointercapture=finish_drag
            on:keydown=on_keydown
            on:dblclick=on_dblclick
        ></div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_are_clamped_and_finite() {
        assert_eq!(clamp_panel_width(300.0, 200.0, 480.0), 300.0);
        assert_eq!(clamp_panel_width(100.0, 200.0, 480.0), 200.0);
        assert_eq!(clamp_panel_width(900.0, 200.0, 480.0), 480.0);
        assert_eq!(clamp_panel_width(f64::NAN, 200.0, 480.0), 200.0);
    }

    #[test]
    fn dragging_right_grows_a_left_panel_and_shrinks_a_right_panel() {
        assert_eq!(
            resized_width(288.0, 50.0, PanelSide::Left, 200.0, 480.0),
            338.0
        );
        assert_eq!(
            resized_width(400.0, 50.0, PanelSide::Right, 260.0, 720.0),
            350.0
        );
        assert_eq!(
            resized_width(288.0, -200.0, PanelSide::Left, 200.0, 480.0),
            200.0
        );
    }

    #[test]
    fn a_panel_leaves_room_for_the_main_pane_inside_its_container() {
        assert_eq!(fit_panel_width(1440.0, 200.0, 480.0, 360.0), 480.0);
        assert_eq!(fit_panel_width(900.0, 200.0, 480.0, 360.0), 480.0);
        assert_eq!(fit_panel_width(700.0, 200.0, 480.0, 360.0), 340.0);
        assert_eq!(fit_panel_width(500.0, 260.0, 720.0, 360.0), 260.0);
    }

    #[test]
    fn storage_keys_are_namespaced_per_panel() {
        assert_eq!(panel_storage_key("sidebar"), "icarus-panel-width:sidebar");
        assert_eq!(panel_storage_key("files"), "icarus-panel-width:files");
    }
}
