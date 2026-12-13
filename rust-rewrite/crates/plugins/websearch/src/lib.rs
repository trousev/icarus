//! Web search: the `Secrets` capability in its natural habitat.
//!
//! The endpoint is a setting, the key is a named door in the vault, and the tool reads both
//! through its `Call`. The service owns the audit: the read is journaled with this plugin as
//! the module, exactly like a provider key read.

use icarus_plugin_api::{
    ABI, Access, Call, Capability, JsonSchema, Manifest, Plugin, SettingDef, Tool, ToolOut,
    schema_of,
};

pub struct WebSearch;

static MANIFEST: Manifest = Manifest {
    id: "websearch",
    name: "Web search",
    version: "0.1.0",
    description: "Searches the web and returns the top results.",
    abi: ABI,
    requires: &[],
    capabilities: &[Capability::Tools, Capability::Secrets, Capability::Settings],
};

#[derive(JsonSchema, serde::Deserialize)]
struct SearchArgs {
    /// What to search for.
    query: String,
}

#[icarus_plugin_api::async_trait]
impl Plugin for WebSearch {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::text("endpoint", "Search API"),
            SettingDef::secret("api_key", "Search API key"),
        ]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::new("web_search", "Search the web and return the top results")
                .min_access(Access::User)
                .schema(schema_of::<SearchArgs>())
                .handle(|args: SearchArgs, call: Call| async move {
                    let endpoint = call
                        .text("endpoint")
                        .map(|endpoint| endpoint.trim().to_owned())
                        .filter(|endpoint| !endpoint.is_empty());
                    let Some(endpoint) = endpoint else {
                        return Ok(ToolOut::error(
                            "web search has no endpoint: an administrator sets one on the plugin's page",
                        ));
                    };
                    let key = call.secrets()?.get("api_key").await?;
                    let mut request = call_http(&endpoint)
                        .get(&endpoint)
                        .query(&[("q", args.query.as_str())]);
                    if let Some(key) = key {
                        request = request.bearer_auth(key);
                    }
                    let response = match request.send().await {
                        Ok(response) => response,
                        Err(error) => {
                            return Ok(ToolOut::error(format!(
                                "the search endpoint did not answer: {error}"
                            )));
                        }
                    };
                    let status = response.status();
                    let raw = response.text().await.unwrap_or_default();
                    if !status.is_success() {
                        return Ok(ToolOut::error(format!(
                            "the search endpoint answered {status}: {}",
                            raw.chars().take(300).collect::<String>()
                        )));
                    }
                    let answer: serde_json::Value = serde_json::from_str(&raw)?;
                    let Some(results) = answer["results"].as_array() else {
                        return Ok(ToolOut::text("No results."));
                    };
                    if results.is_empty() {
                        return Ok(ToolOut::text("No results."));
                    }
                    let lines: Vec<String> = results
                        .iter()
                        .take(5)
                        .map(|result| {
                            format!(
                                "- {} — {}",
                                result["title"].as_str().unwrap_or("result"),
                                result["url"].as_str().unwrap_or("")
                            )
                        })
                        .collect();
                    Ok(ToolOut::text(lines.join("\n")))
                }),
        ]
    }
}

/// A client per call: search is rare, a shared pool would outlive its purpose.
fn call_http(_endpoint: &str) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap_or_default()
}
