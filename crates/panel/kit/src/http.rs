//! The transport: `fetch` with JSON in and out. A plugin page uses the same one the panel does,
//! so an error looks the same everywhere.

use serde::de::DeserializeOwned;
use serde::Serialize;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, RequestInit, Response};

/// A failed request: the HTTP status when a response arrived, and the service's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpError {
    /// `0` when the request never got a response (network or browser failure).
    pub status: u16,
    pub message: String,
}

/// `GET`, parsed as JSON.
pub async fn get<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    get_with_status(url).await.map_err(|error| error.message)
}

/// `GET`, parsed as JSON, keeping the HTTP status so a page can tell 403, 404 and the rest apart.
pub async fn get_with_status<T: DeserializeOwned>(url: &str) -> Result<T, HttpError> {
    let init = RequestInit::new();
    init.set_method("GET");
    let response = fetch(url, &init)
        .await
        .map_err(|message| HttpError { status: 0, message })?;
    let status = response.status();
    if !response.ok() {
        return Err(HttpError {
            status,
            message: error_message(response).await,
        });
    }
    json(response)
        .await
        .map_err(|message| HttpError { status, message })
}

/// `POST` with a JSON body.
pub async fn post_json<T: DeserializeOwned, B: Serialize>(
    url: &str,
    body: &B,
) -> Result<T, String> {
    request_json("POST", url, body).await
}

/// A JSON body in, JSON out.
pub async fn request_json<T: DeserializeOwned, B: Serialize>(
    method: &str,
    url: &str,
    body: &B,
) -> Result<T, String> {
    let body = serde_json::to_string(body).map_err(|error| error.to_string())?;
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(|error| format!("{error:?}"))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|error| format!("{error:?}"))?;
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));

    let response = fetch(url, &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    json(response).await
}

/// A JSON body in, no response body out, for a `PATCH` or a `POST` that answers 204.
pub async fn send_json<B: Serialize>(method: &str, url: &str, body: &B) -> Result<(), String> {
    let body = serde_json::to_string(body).map_err(|error| error.to_string())?;
    let init = RequestInit::new();
    init.set_method(method);
    let headers = Headers::new().map_err(|error| format!("{error:?}"))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|error| format!("{error:?}"))?;
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));
    let response = fetch(url, &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    Ok(())
}

/// A request with no body, for a `PATCH` or a `DELETE`.
pub async fn send(method: &str, url: &str) -> Result<(), String> {
    let init = RequestInit::new();
    init.set_method(method);
    let response = fetch(url, &init).await?;
    if !response.ok() {
        return Err(error_message(response).await);
    }
    Ok(())
}

/// `fetch` with the init the caller built.
pub async fn fetch(url: &str, init: &RequestInit) -> Result<Response, String> {
    let window = web_sys::window().expect("no window");
    let promise = window.fetch_with_str_and_init(url, init);
    JsFuture::from(promise)
        .await
        .map_err(|error| format!("{error:?}"))?
        .dyn_into()
        .map_err(|error| format!("{error:?}"))
}

pub async fn json<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    let promise = response.json().map_err(|error| format!("{error:?}"))?;
    let value = JsFuture::from(promise)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let text = js_sys::JSON::stringify(&value)
        .ok()
        .and_then(|text| text.as_string())
        .unwrap_or_default();
    serde_json::from_str(&text).map_err(|error| format!("{error}"))
}

/// The `{"error": …}` body the service sends, or the status line.
pub async fn error_message(response: Response) -> String {
    let status = response.status();
    let Ok(promise) = response.text() else {
        return format!("HTTP {status}");
    };
    let Ok(value) = JsFuture::from(promise).await else {
        return format!("HTTP {status}");
    };
    let text = value.as_string().unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| {
            value["error"]["message"]
                .as_str()
                .or_else(|| value["error"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            if text.is_empty() {
                format!("HTTP {status}")
            } else {
                text
            }
        })
}
