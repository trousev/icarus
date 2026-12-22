//! Evals: labelled conversations, the plugin's real AI surface, a model and a judge.
//!
//! Run through `./script/evals --plugin <id>`; the script loads the DeepInfra key from `.env`.
//! Evals are not CI: they call a real model, are non-deterministic and cost money.

mod dataset;
mod extension;
mod judge;
mod provider;
mod runner;
mod surface;
mod world;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use anyhow::{Context, bail};
use chrono::Utc;
use provider::{Model, Role};
use serde::Serialize;
use serde_json::json;

const DEFAULT_SYSTEM: &str = "You are Icarus, a helpful assistant. Answer in the user's language. Use a tool only when the answer depends on what the tool returns; small talk, translations, explanations and creative tasks do not need one.";

const USAGE: &str = "\
./script/evals --plugin <id> [--case <id>] [--no-judge] [--verbose]

  --plugin <id>  the plugin whose dataset in evals/<id>/dataset.json runs
  --case <id>    one case instead of the whole dataset
  --list         print the cases and their labels, run nothing
  --no-judge     run the conversations without a verdict; prints every transcript
  --verbose      print every transcript, not only the failed ones

Keys: DEEPINFRA_API_KEY from the checkout's .env. Models: ICARUS_EVAL_MODEL,
ICARUS_EVAL_JUDGE_MODEL. Results go to evals/<id>/results/.
";

#[derive(Serialize)]
struct CaseResult {
    id: String,
    expect: String,
    passed: Option<bool>,
    reason: Option<String>,
    error: Option<String>,
    transcript: runner::CaseRun,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("[x] {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<ExitCode> {
    let mut plugin_id = None;
    let mut only = None;
    let mut list = false;
    let mut use_judge = true;
    let mut verbose = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugin" => plugin_id = Some(args.next().context("--plugin needs a value")?),
            "--case" => only = Some(args.next().context("--case needs a value")?),
            "--list" => list = true,
            "--no-judge" => {
                use_judge = false;
                verbose = true;
            }
            "--verbose" | "-v" => verbose = true,
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            other => bail!("unknown argument `{other}` (see --help)"),
        }
    }
    let plugin_id = plugin_id.context("--plugin is required (see --help)")?;

    let evals_root = evals_root();
    let dataset = dataset::Dataset::load(&evals_root.join(&plugin_id).join("dataset.json"))?;
    if dataset.plugin != plugin_id {
        bail!(
            "evals/{plugin_id}/dataset.json says `plugin: {}`: the folder and the id must match",
            dataset.plugin
        );
    }

    let plugin = icarus_pluginset::install()
        .into_iter()
        .find(|plugin| plugin.manifest().id == plugin_id);
    if plugin.is_none() && plugin_id != "language" {
        bail!("there is no plugin `{plugin_id}` in the installation");
    }

    if list {
        for case in &dataset.cases {
            println!("{}\n    {}", case.id, case.expect.trim());
        }
        return Ok(ExitCode::SUCCESS);
    }

    let cases: Vec<&dataset::Case> = match &only {
        Some(id) => dataset.cases.iter().filter(|case| &case.id == id).collect(),
        None => dataset.cases.iter().collect(),
    };
    if cases.is_empty() {
        bail!(
            "there is no case `{}` in evals/{plugin_id}/dataset.json",
            only.unwrap_or_default()
        );
    }

    let work_dir = target_root().join("evals");
    if plugin_id == "subagents" {
        prepare_subagent_evals(&work_dir)?;
    }
    let surface = match plugin {
        Some(plugin) => surface::Surface::build(plugin, &work_dir).await?,
        None => surface::Surface::build_engine_language(&work_dir).await?,
    };
    // PostgreSQL boots only for a dataset that declares a world: the clock has no database.
    let embedded = if cases.iter().any(|case| case.world.is_some()) {
        Some(world::Embedded::open().await?)
    } else {
        None
    };
    let subject = Arc::new(Model::from_env(Role::Subject)?);
    let model = Arc::clone(&subject) as Arc<dyn icarus_plugin_api::Model>;
    let judge = if use_judge {
        Some(Model::from_env(Role::Judge)?)
    } else {
        None
    };

    let tools = surface.tool_names();
    println!(
        "plugin `{plugin_id}` — {} case(s), model {}, tools: {}",
        cases.len(),
        subject.name(),
        if tools.is_empty() {
            "none".to_owned()
        } else {
            tools.join(", ")
        }
    );
    let ran_at = Utc::now();
    let mut results = Vec::new();
    for case in cases {
        let world = match (&embedded, &case.world) {
            (Some(embedded), Some(spec)) => {
                embedded
                    .world(surface.plugin.as_ref(), spec, Some(Arc::clone(&model)))
                    .await?
            }
            _ => world::World::empty().with_model(Arc::clone(&model)),
        };
        let base = case
            .system
            .as_deref()
            .or(dataset.system.as_deref())
            .unwrap_or(DEFAULT_SYSTEM);
        let (system, settings) = surface.system_prompt(&world, case, base).await?;
        if let Some(spec) = &case.world {
            surface.seed(&world, &spec.memories, &settings).await?;
            world.backdate_memories(&spec.memories).await?;
            surface.seed_files(&world, &spec.files, &settings).await?;
        }
        let transcript = runner::run(
            &surface,
            &subject,
            case,
            &world,
            &system,
            &settings,
            dataset.max_steps,
        )
        .await;
        let mut error = transcript.error.clone();
        let mut verdict = None;
        if error.is_none()
            && let Some(judge) = &judge
        {
            match judge::judge(judge, &case.expect, &transcript, Utc::now()).await {
                Ok(result) => verdict = Some(result),
                Err(failure) => error = Some(format!("the judge failed: {failure:#}")),
            }
        }
        let passed = verdict.as_ref().map(|verdict| verdict.pass);
        let reason = verdict.as_ref().map(|verdict| verdict.reason.clone());
        match passed {
            Some(true) => println!("[ok]    {}", case.id),
            Some(false) => println!(
                "[fail]  {} — {}",
                case.id,
                reason.as_deref().unwrap_or_default()
            ),
            None if error.is_some() => println!(
                "[error] {} — {}",
                case.id,
                error.as_deref().unwrap_or_default()
            ),
            None => println!("[ran]   {}", case.id),
        }
        if verbose || passed == Some(false) || error.is_some() {
            println!();
            println!("{}", runner::render(&transcript));
            println!();
        }
        results.push(CaseResult {
            id: case.id.clone(),
            expect: case.expect.clone(),
            passed,
            reason,
            error,
            transcript,
        });
    }

    println!();
    if judge.is_none() {
        println!("{} case(s) ran (no judge)", results.len());
    } else {
        let passed = results
            .iter()
            .filter(|result| result.passed == Some(true))
            .count();
        let failed = results
            .iter()
            .filter(|result| result.passed == Some(false))
            .count();
        let errors = results
            .iter()
            .filter(|result| result.passed.is_none() && result.error.is_some())
            .count();
        println!(
            "{} case(s): {passed} passed, {failed} failed, {errors} error(s)",
            results.len()
        );
    }

    let results_dir = evals_root.join(&plugin_id).join("results");
    std::fs::create_dir_all(&results_dir)
        .with_context(|| format!("creating {}", results_dir.display()))?;
    let path = results_dir.join(format!("{}.json", ran_at.format("%Y-%m-%dT%H-%M-%SZ")));
    let report = json!({
        "plugin": plugin_id,
        "model": subject.name(),
        "judge_model": judge.as_ref().map(|judge| judge.name()),
        "started_at": ran_at.to_rfc3339(),
        "cases": results,
    });
    std::fs::write(&path, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("writing {}", path.display()))?;
    println!("results: {}", path.display());

    let bad = results
        .iter()
        .any(|result| result.passed == Some(false) || result.error.is_some());
    Ok(if bad {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// The subagents extension spawns real child pi processes. Point it at the installed pi and a
/// temporary agent directory whose only provider is the eval model, so a child talks to the
/// same model the parent under test does without any production credentials or config.
fn prepare_subagent_evals(work_dir: &std::path::Path) -> anyhow::Result<()> {
    let key = std::env::var("ICARUS_EVAL_API_KEY")
        .or_else(|_| std::env::var("DEEPINFRA_API_KEY"))
        .map_err(|_| {
            anyhow::anyhow!("subagent evals need DEEPINFRA_API_KEY or ICARUS_EVAL_API_KEY")
        })?;
    let base_url = std::env::var("ICARUS_EVAL_BASE_URL")
        .unwrap_or_else(|_| "https://api.deepinfra.com/v1/openai".to_owned());
    let model = std::env::var("ICARUS_EVAL_MODEL")
        .unwrap_or_else(|_| "deepseek-ai/DeepSeek-V4.1-Flash".to_owned());
    let agent = work_dir.join("subagents-agent");
    std::fs::create_dir_all(&agent)?;
    let models = json!({
        "providers": {
            "evals": {
                "name": "Eval model",
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "$ICARUS_EVAL_CHILD_KEY",
                "compat": {
                    "supportsDeveloperRole": false,
                    "thinkingFormat": "openai",
                    "supportsReasoningEffort": true
                },
                "models": [{
                    "id": model,
                    "name": model,
                    "reasoning": false,
                    "input": ["text"],
                    "contextWindow": 131072,
                    "maxTokens": 4096
                }]
            }
        }
    });
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&models)? + "\n",
    )?;

    let pi = match std::env::var("ICARUS_SUBAGENT_PI") {
        Ok(value) if !value.trim().is_empty() => Some(std::path::PathBuf::from(value)),
        _ => {
            let guess = std::path::Path::new("target/pi/node_modules/.bin/pi");
            guess.exists().then(|| guess.to_path_buf())
        }
    };
    let Some(pi) = pi else {
        bail!("no pi binary for subagent evals: run ./script/pi or set ICARUS_SUBAGENT_PI");
    };
    let pi = std::fs::canonicalize(&pi)
        .with_context(|| format!("resolving the pi binary {}", pi.display()))?;
    // The eval process runs before any async work; extensions inherit these variables.
    unsafe {
        std::env::set_var("ICARUS_EVAL_CHILD_KEY", &key);
        std::env::set_var("PI_CODING_AGENT_DIR", &agent);
        std::env::set_var("ICARUS_SUBAGENT_PI", &pi);
        std::env::set_var("ICARUS_SUBAGENT_DEFAULT_MODEL", format!("evals/{model}"));
        std::env::set_var("EVAL_MODEL", format!("evals/{model}"));
    }
    Ok(())
}

fn evals_root() -> PathBuf {
    if let Ok(root) = std::env::var("ICARUS_EVALS_DIR") {
        return PathBuf::from(root);
    }
    clean(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals"))
}

fn target_root() -> PathBuf {
    clean(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
}

fn clean(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}
