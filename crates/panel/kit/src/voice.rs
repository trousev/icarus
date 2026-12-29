//! Browser voice capture: microphone -> `MediaRecorder` -> one audio `Blob`.
//!
//! The composer owns the UI state; this module only owns the browser objects, so a stopped,
//! cancelled or failed recording always releases the microphone tracks. Browser objects stay in
//! a thread-local slot and the handle itself is `Copy + Send + Sync`, so reactive closures and
//! component cleanups can hold it.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
};

use wasm_bindgen::{closure::Closure, JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Blob, BlobEvent, BlobPropertyBag, MediaRecorder, MediaRecorderOptions, MediaStream,
    MediaStreamConstraints, MediaStreamTrack,
};

pub const MAX_SECONDS: u32 = 120;

const MIME_CANDIDATES: [&str; 5] = [
    "audio/webm;codecs=opus",
    "audio/webm",
    "audio/ogg;codecs=opus",
    "audio/mp4",
    "audio/mpeg",
];

pub enum StartError {
    Unsupported,
    PermissionDenied,
    NotFound,
    Failed(String),
}

type Completion = Box<dyn FnOnce(Result<Blob, String>)>;

struct Inner {
    stream: Option<MediaStream>,
    recorder: Option<MediaRecorder>,
    mime: String,
    chunks: Vec<Blob>,
    cancelled: bool,
    completion: Option<Completion>,
    error_listener: Option<Box<dyn FnOnce(String)>>,
    // Kept alive while the recorder lives; the closures hold only a Weak reference back.
    _handlers: Option<Handlers>,
}

struct Handlers {
    _data: Closure<dyn FnMut(BlobEvent)>,
    _stop: Closure<dyn FnMut(web_sys::Event)>,
    _error: Closure<dyn FnMut(web_sys::Event)>,
}

thread_local! {
    static ACTIVE: RefCell<HashMap<u64, Rc<RefCell<Inner>>>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

#[derive(Clone, Copy, Debug)]
pub struct VoiceRecorder {
    id: u64,
}

/// A `Send + Sync` token a component cleanup can hold to release the microphone and the slot.
#[derive(Clone, Copy, Debug)]
pub struct VoiceCleanup {
    id: u64,
}

impl VoiceCleanup {
    pub fn cancel(&self) {
        let slot = ACTIVE.with(|active| active.borrow_mut().remove(&self.id));
        if let Some(slot) = slot {
            cancel_inner(&slot);
        }
    }
}

impl VoiceRecorder {
    pub fn new() -> Self {
        let id = NEXT_ID.with(|next| {
            let id = next.get();
            next.set(id + 1);
            id
        });
        ACTIVE.with(|active| {
            active.borrow_mut().insert(
                id,
                Rc::new(RefCell::new(Inner {
                    stream: None,
                    recorder: None,
                    mime: String::new(),
                    chunks: Vec::new(),
                    cancelled: false,
                    completion: None,
                    error_listener: None,
                    _handlers: None,
                })),
            );
        });
        Self { id }
    }

    fn slot(&self) -> Option<Rc<RefCell<Inner>>> {
        ACTIVE.with(|active| active.borrow().get(&self.id).cloned())
    }

    /// A token for a component cleanup closure (which must be Send + Sync).
    pub fn cleanup_token(&self) -> VoiceCleanup {
        VoiceCleanup { id: self.id }
    }

    /// Ask for the microphone and start recording. Returns the chosen MIME type.
    pub async fn start(&self) -> Result<String, StartError> {
        let Some(slot) = self.slot() else {
            return Err(StartError::Failed("recording is not available".to_owned()));
        };
        let window = web_sys::window().ok_or(StartError::Unsupported)?;
        let has_recorder = js_sys::Reflect::get(&window, &JsValue::from_str("MediaRecorder"))
            .map(|value| !value.is_undefined() && !value.is_null())
            .unwrap_or(false);
        if !has_recorder {
            return Err(StartError::Unsupported);
        }
        let devices = window
            .navigator()
            .media_devices()
            .map_err(|_| StartError::Unsupported)?;
        let Some(mime) = MIME_CANDIDATES
            .iter()
            .find(|candidate| MediaRecorder::is_type_supported(candidate))
            .copied()
        else {
            return Err(StartError::Unsupported);
        };

        let constraints = MediaStreamConstraints::new();
        constraints.set_audio_bool(true);
        constraints.set_video_bool(false);
        let promise = devices
            .get_user_media_with_constraints(&constraints)
            .map_err(|error| classify_media_error(&error))?;
        let stream: MediaStream = JsFuture::from(promise)
            .await
            .map_err(|error| classify_media_error(&error))?
            .dyn_into()
            .map_err(|error| StartError::Failed(js_error(&error)))?;
        // The component may have gone away while the permission prompt was open.
        if self.slot().is_none() {
            stop_stream(stream);
            return Err(StartError::Failed("recording was cancelled".to_owned()));
        }

        let options = MediaRecorderOptions::new();
        options.set_mime_type(mime);
        let recorder = match MediaRecorder::new_with_media_stream_and_media_recorder_options(
            &stream, &options,
        ) {
            Ok(recorder) => recorder,
            Err(error) => {
                stop_stream(stream);
                return Err(StartError::Failed(js_error(&error)));
            }
        };

        let weak: Weak<RefCell<Inner>> = Rc::downgrade(&slot);
        let data_weak = weak.clone();
        let data = Closure::<dyn FnMut(BlobEvent)>::new(move |event: BlobEvent| {
            let Some(inner) = data_weak.upgrade() else {
                return;
            };
            if let Some(data) = event.data() {
                inner.borrow_mut().chunks.push(data);
            }
        });
        let stop_weak = weak.clone();
        let stop = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let Some(inner) = stop_weak.upgrade() else {
                return;
            };
            let (completion, chunks, mime) = {
                let mut inner = inner.borrow_mut();
                inner.stop_media();
                let completion = inner.completion.take();
                let chunks = std::mem::take(&mut inner.chunks);
                let mime = inner.mime.clone();
                (completion, chunks, mime)
            };
            let Some(completion) = completion else {
                return;
            };
            completion(blob_from(chunks, &mime));
        });
        let error_weak = weak;
        let error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let Some(inner) = error_weak.upgrade() else {
                return;
            };
            let (completion, listener) = {
                let mut inner = inner.borrow_mut();
                inner.cancelled = true;
                inner.stop_media();
                (inner.completion.take(), inner.error_listener.take())
            };
            if let Some(completion) = completion {
                completion(Err("recording failed".to_owned()));
            } else if let Some(listener) = listener {
                listener("recording failed".to_owned());
            }
        });

        recorder.set_ondataavailable(Some(data.as_ref().unchecked_ref()));
        recorder.set_onstop(Some(stop.as_ref().unchecked_ref()));
        recorder.set_onerror(Some(error.as_ref().unchecked_ref()));

        {
            let mut inner = slot.borrow_mut();
            inner.stop_media();
            inner.mime = mime.to_owned();
            inner.chunks.clear();
            inner.cancelled = false;
            inner.completion = None;
            inner.error_listener = None;
            inner.stream = Some(stream);
            inner.recorder = Some(recorder.clone());
            inner._handlers = Some(Handlers {
                _data: data,
                _stop: stop,
                _error: error,
            });
        }

        if let Err(error) = recorder.start() {
            let mut inner = slot.borrow_mut();
            inner.stop_media();
            inner._handlers = None;
            return Err(StartError::Failed(js_error(&error)));
        }
        Ok(mime.to_owned())
    }

    /// Called when the recorder fails while nobody has called `stop` yet.
    pub fn on_error(&self, listener: impl FnOnce(String) + 'static) {
        if let Some(slot) = self.slot() {
            slot.borrow_mut().error_listener = Some(Box::new(listener));
        }
    }

    /// Stop and deliver the finished recording to `on_done`.
    pub fn stop(&self, on_done: impl FnOnce(Result<Blob, String>) + 'static) {
        let Some(slot) = self.slot() else {
            on_done(Err("no recording is in progress".to_owned()));
            return;
        };
        let mut inner = slot.borrow_mut();
        let Some(recorder) = inner.recorder.clone() else {
            drop(inner);
            on_done(Err("no recording is in progress".to_owned()));
            return;
        };
        inner.completion = Some(Box::new(on_done));
        if let Err(error) = recorder.stop() {
            inner.stop_media();
            let completion = inner.completion.take();
            drop(inner);
            if let Some(completion) = completion {
                completion(Err(js_error(&error)));
            }
        }
    }

    /// Drop the current recording and release the microphone; no result is delivered.
    pub fn cancel(&self) {
        if let Some(slot) = self.slot() {
            cancel_inner(&slot);
        }
    }
}

impl Default for VoiceRecorder {
    fn default() -> Self {
        Self::new()
    }
}

fn cancel_inner(slot: &Rc<RefCell<Inner>>) {
    let mut inner = slot.borrow_mut();
    inner.cancelled = true;
    inner.completion = None;
    inner.error_listener = None;
    inner.chunks.clear();
    if let Some(recorder) = inner.recorder.take() {
        let _ = recorder.stop();
    }
    inner.stop_media();
}

impl Inner {
    fn stop_media(&mut self) {
        self.recorder = None;
        if let Some(stream) = self.stream.take() {
            stop_stream(stream);
        }
    }
}

fn stop_stream(stream: MediaStream) {
    let tracks = stream.get_tracks();
    for index in 0..tracks.length() {
        if let Ok(track) = tracks.get(index).dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

fn blob_from(chunks: Vec<Blob>, mime: &str) -> Result<Blob, String> {
    let parts = js_sys::Array::new();
    for chunk in chunks {
        parts.push(&chunk);
    }
    let options = BlobPropertyBag::new();
    options.set_type(mime);
    Blob::new_with_blob_sequence_and_options(&parts, &options).map_err(|error| js_error(&error))
}

/// A filename whose extension matches the recording MIME type.
pub fn filename_for(mime: &str) -> String {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let extension = match base.as_str() {
        "audio/webm" => "webm",
        "audio/ogg" => "ogg",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/flac" => "flac",
        _ => "audio",
    };
    format!("voice.{extension}")
}

fn error_name(value: &JsValue) -> Option<String> {
    js_sys::Reflect::get(value, &JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string())
}

fn js_error(value: &JsValue) -> String {
    if let Ok(message) = js_sys::Reflect::get(value, &JsValue::from_str("message")) {
        if let Some(message) = message.as_string() {
            if !message.is_empty() {
                return message;
            }
        }
    }
    value
        .as_string()
        .unwrap_or_else(|| format!("{value:?}"))
        .trim()
        .to_owned()
}

fn classify_media_error(error: &JsValue) -> StartError {
    match error_name(error).as_deref() {
        Some("NotAllowedError" | "PermissionDeniedError" | "SecurityError") => {
            StartError::PermissionDenied
        }
        Some("NotFoundError" | "DevicesNotFoundError") => StartError::NotFound,
        _ => StartError::Failed(js_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::filename_for;

    #[test]
    fn the_filename_matches_the_recording_type() {
        assert_eq!(filename_for("audio/webm;codecs=opus"), "voice.webm");
        assert_eq!(filename_for("audio/ogg"), "voice.ogg");
        assert_eq!(filename_for("audio/mp4;codecs=mp4a.40.2"), "voice.m4a");
        assert_eq!(filename_for("application/octet-stream"), "voice.audio");
    }
}
