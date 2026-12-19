//! Tools: a Rust function with typed arguments, run in the service.

use std::{future::Future, pin::Pin, sync::Arc};

use icarus_core::Access;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{Call, JsonSchema, Result};

/// What a tool hands back to pi: text for the model, and whether the call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOut {
    pub text: String,
    pub is_error: bool,
}

impl ToolOut {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

type Handler =
    Arc<dyn Fn(Value, Call) -> Pin<Box<dyn Future<Output = Result<ToolOut>> + Send>> + Send + Sync>;

/// Whether a tool can change files, memory or other durable state on the person's behalf.
/// Private conversations only get read-only tools, so every declaration has to say which it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolMode {
    ReadOnly,
    Writes,
}

/// One tool. The name is what the model calls; the schema is what it may send.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub min_access: Access,
    pub mode: ToolMode,
    pub schema: Value,
    handler: Option<Handler>,
}

impl Tool {
    /// A tool that only reads or searches; it stays available in a private conversation.
    pub fn read(name: &'static str, description: &'static str) -> Self {
        Self::with_mode(name, description, ToolMode::ReadOnly)
    }

    /// A tool that writes files, memory or other state; it is absent in a private conversation.
    pub fn write(name: &'static str, description: &'static str) -> Self {
        Self::with_mode(name, description, ToolMode::Writes)
    }

    fn with_mode(name: &'static str, description: &'static str, mode: ToolMode) -> Self {
        Self {
            name,
            description,
            min_access: Access::User,
            mode,
            schema: json_object(),
            handler: None,
        }
    }

    /// The JSON Schema of the arguments, usually [`schema_of`] of a struct.
    pub fn schema(mut self, schema: Value) -> Self {
        self.schema = schema;
        self
    }

    /// Tools are not offered below this level (the prompt catalog and the bridge both respect it).
    pub fn min_access(mut self, access: Access) -> Self {
        self.min_access = access;
        self
    }

    /// The handler: arguments are deserialized into `A` before it runs.
    pub fn handle<A, F, Fut>(mut self, handler: F) -> Self
    where
        A: DeserializeOwned + Send + 'static,
        F: Fn(A, Call) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOut>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.handler = Some(Arc::new(move |args: Value, call: Call| {
            let handler = handler.clone();
            Box::pin(async move {
                let args: A = serde_json::from_value(args).map_err(|error| {
                    anyhow::anyhow!("the arguments do not match the tool schema: {error}")
                })?;
                handler(args, call).await
            })
        }));
        self
    }

    pub async fn call(&self, args: Value, call: Call) -> Result<ToolOut> {
        let Some(handler) = self.handler.clone() else {
            anyhow::bail!("the tool `{}` has no handler", self.name);
        };
        handler(args, call).await
    }

    pub fn has_handler(&self) -> bool {
        self.handler.is_some()
    }
}

/// The JSON Schema of a struct with [`JsonSchema`]. `$schema` and `title` are dropped: pi treats
/// the value as typebox parameters, and the two keywords mean nothing there.
pub fn schema_of<T: JsonSchema>() -> Value {
    let mut schema =
        serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|_| json_object());
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
    }
    schema
}

fn json_object() -> Value {
    Value::Object(Map::from_iter([
        ("type".to_owned(), Value::String("object".to_owned())),
        ("properties".to_owned(), Value::Object(Map::new())),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_of_describes_a_struct() {
        #[derive(JsonSchema)]
        struct Args {
            #[allow(dead_code)]
            title: String,
        }
        let schema = schema_of::<Args>();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["title"]["type"], "string");
        assert!(schema.get("$schema").is_none());
    }
}
