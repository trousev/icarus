// Icarus subagents: self-contained tasks delegated to separate pi processes.
//
// The child reads and searches in its own context and returns only a compact report, so the
// parent pays for the conclusion, not for the road to it. The tool is blocking: it returns only
// after the last task finishes, fails or is aborted. No nesting: a child gets depth 1, the tool
// is not registered there, and `--exclude-tools subagent` is the second lock.

import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export const DEPTH_ENV = "ICARUS_SUBAGENT_DEPTH";
export const DEFAULT_CONCURRENCY = 4;
export const MAX_CONCURRENCY = 8;
export const DEFAULT_MAX_TASKS = 40;
export const DEFAULT_TASK_TIMEOUT_MS = 300_000;
export const DEFAULT_BUDGET_MS = 900_000;
const OUTPUT_LIMIT = 8000;
const PROGRESS_INTERVAL_MS = 700;
const ACTION_LIMIT = 10;
const ACTION_CHARS = 160;

export const ALL_TOOLS = [
  "read",
  "bash",
  "edit",
  "write",
  "grep",
  "find",
  "ls",
  "web_search",
  "web_fetch",
  "clock_now",
];

export const AGENTS = {
  scout: {
    name: "scout",
    label: "reads files and inspects directories",
    tools: ["read", "grep", "find", "ls", "bash"],
    systemPrompt: [
      "You are Icarus's scout. Your job is to inspect quickly what you were sent to inspect",
      "and return a compressed, exact answer: what you found, where exactly (path, line, name),",
      "and what follows from it.",
      "You do not edit files or run long commands: only read and look.",
      "Reply in the language of the task, without preambles like 'so' or 'I looked' — facts first.",
      "If there is no answer, say so in one line and list what you checked.",
    ].join(" "),
    tier: "fast",
  },
  researcher: {
    name: "researcher",
    label: "searches the web, reads pages and files",
    tools: ["web_search", "web_fetch", "read", "find", "ls"],
    systemPrompt: [
      "You are Icarus's researcher. You are given a concrete question and you look for the answer",
      "on the web: several queries, different wording, then reading pages.",
      "Return a short summary and source URLs (plain URLs).",
      "Answer concisely: the parent sees a bounded report, and anything over the limit is cut.",
      "If there is a lot of data, do not dump it into the answer: put the details into a file in the",
      "current directory (for example subagent-notes/<topic>.md), and return the path plus the main",
      "points in five to ten lines.",
      "Do not invent prices, dates or names: what you did not see in the results or on a page does not exist.",
      "If sources disagree, show both and say which is more reliable and why.",
      "Reply in the language of the task, without fluff.",
    ].join(" "),
    tier: "fast",
  },
  checker: {
    name: "checker",
    label: "independently verifies someone else's claim",
    tools: ["read", "grep", "find", "ls", "web_search", "web_fetch"],
    systemPrompt: [
      "You are Icarus's checker. You are given someone else's claim, passage, plan or code,",
      "and your job is not to agree with the author but to find where they are wrong.",
      "Check substance: numbers, facts, names, dates, logical conclusions, missing conditions.",
      "What can be checked externally — check it (search, pages), but do not invent confirmations:",
      "if you did not open a source, say so.",
      "Do not rewrite the work for the author and do not praise it: first a one-line verdict",
      "(confirmed / has errors / cannot verify), then a list of concrete findings with location",
      "and reason. If you found no errors, say so directly; do not invent them to seem useful.",
      "If checking a file or code, read the whole file, not only the pasted fragment.",
      "Reply concisely in the language of the task: verdict and findings, without retelling the text.",
    ].join(" "),
    tier: "check",
  },
  worker: {
    name: "worker",
    label: "everything: files, edits, commands, web search, time",
    tools: ALL_TOOLS,
    systemPrompt: [
      "You are Icarus's worker. You are given a concrete job and you finish it: read, edit, verify.",
      "Do not touch anything outside what the task needs, and do not delete other people's work.",
      "Answer briefly: the parent sees only the beginning of a long answer, the rest is cut.",
      "Long data or write-ups — put them into a file in the current directory and return the path,",
      "not the entire text; likewise for scans and logs — file plus summary.",
      "Return what you did: which files you changed, what you checked, what remains open.",
      "Reply in the language of the task and keep it short.",
    ].join(" "),
    tier: "strong",
  },
};

const STATUS_WORD = {
  queued: "queued",
  running: "running",
  ok: "done",
  error: "error",
  aborted: "stopped",
  skipped: "skipped",
};

function numberFrom(value, fallback) {
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : fallback;
}

function clamp(value, min, max) {
  return Math.min(Math.max(value, min), max);
}

export function readPluginSettings(env = process.env) {
  let raw = {};
  try {
    raw = JSON.parse(env.ICARUS_PLUGIN_SUBAGENTS_SETTINGS ?? "{}") ?? {};
  } catch {
    raw = {};
  }
  const get = (key, fallbackEnv, fallback) => {
    const value = raw[key];
    if (value !== undefined && value !== null && value !== "") return value;
    const fromEnv = env[fallbackEnv];
    if (fromEnv !== undefined && fromEnv !== "") return fromEnv;
    return fallback;
  };
  return {
    concurrency: clamp(
      numberFrom(get("concurrency", "ICARUS_SUBAGENT_CONCURRENCY", DEFAULT_CONCURRENCY), DEFAULT_CONCURRENCY),
      1,
      MAX_CONCURRENCY,
    ),
    maxTasks: clamp(
      numberFrom(get("max_tasks", "ICARUS_SUBAGENT_MAX_TASKS", DEFAULT_MAX_TASKS), DEFAULT_MAX_TASKS),
      1,
      DEFAULT_MAX_TASKS,
    ),
    taskTimeoutMs: numberFrom(
      get("task_timeout_seconds", "ICARUS_SUBAGENT_TASK_TIMEOUT_MS", DEFAULT_TASK_TIMEOUT_MS / 1000),
      DEFAULT_TASK_TIMEOUT_MS / 1000,
    ) * 1000,
    budgetMs: numberFrom(
      get("budget_seconds", "ICARUS_SUBAGENT_BUDGET_MS", DEFAULT_BUDGET_MS / 1000),
      DEFAULT_BUDGET_MS / 1000,
    ) * 1000,
    modelFast: String(get("model_fast", "ICARUS_MODEL_FAST", "") ?? "").trim(),
    modelStrong: String(get("model_strong", "ICARUS_MODEL_STRONG", "") ?? "").trim(),
    modelCheck: String(get("model_check", "ICARUS_MODEL_CHECK", "") ?? "").trim(),
  };
}

export function taskModelOf(raw) {
  const value = (raw ?? "").trim();
  if (!value) return {};
  const lower = value.toLowerCase();
  if (lower === "fast" || lower === "strong" || lower === "check") return { tier: lower };
  if (/^[a-zA-Z0-9._-]+\/.+/i.test(value)) return { model: value };
  return {
    error: `unknown model '${value}': use a tier name (fast, strong, check) or an explicit provider/id`,
  };
}

export function shortModel(model) {
  if (!model) return "";
  return ` · ${model.split("/").pop() || model}`;
}

export function agentNameOf(name) {
  const wanted = String(name ?? "").trim().toLowerCase();
  return Object.hasOwn(AGENTS, wanted) ? wanted : null;
}

export function agentsLine() {
  return Object.values(AGENTS)
    .map((agent) => `${agent.name} — ${agent.label}`)
    .join("; ");
}

export function rememberAction(actions, action) {
  const text = action.trim();
  if (!text || actions[actions.length - 1] === text) return false;
  actions.push(text);
  if (actions.length > ACTION_LIMIT) actions.splice(0, actions.length - ACTION_LIMIT);
  return true;
}

export function activityOf(toolName, args) {
  const record = args && typeof args === "object" ? args : {};
  const first = ["query", "url", "path", "file_path", "file", "command", "name"]
    .map((key) => record[key])
    .find((value) => typeof value === "string" && value.trim() !== "");
  const detail = first ? first.split("\n")[0] : "";
  const clipped = detail.length > 90 ? `${detail.slice(0, 89)}…` : detail;
  return clipped ? `${toolName}: ${clipped}` : toolName;
}

function textOfContent(content) {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((part) => part && typeof part === "object" && part.type === "text" && typeof part.text === "string")
    .map((part) => part.text)
    .join("\n");
}

function killChild(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  const timer = setTimeout(() => {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
  }, 3000);
  timer.unref?.();
}

function piInvocation(env = process.env) {
  const explicit = env.ICARUS_SUBAGENT_PI?.trim();
  if (explicit) return { command: explicit, args: [] };
  const script = process.argv[1];
  if (script && fs.existsSync(script)) return { command: process.execPath, args: [script] };
  const name = path.basename(process.execPath).toLowerCase();
  if (!/^(node|bun)(\.exe)?$/.test(name)) return { command: process.execPath, args: [] };
  return { command: "pi", args: [] };
}

export function buildChildArgs(options) {
  const { spec, model, systemPromptFile, childBridge, tools = spec.tools } = options;
  const args = [
    "--mode",
    "json",
    "-p",
    "--no-session",
    "--no-context-files",
    "--no-prompt-templates",
    "--no-extensions",
    "--no-mcp",
  ];
  if (childBridge) args.push("-e", childBridge);
  args.push("--tools", tools.join(","));
  args.push("--exclude-tools", "subagent");
  if (model) args.push("--model", model);
  args.push("--append-system-prompt", systemPromptFile);
  return args;
}

export function renderProgress(states, limits, elapsedMs) {
  const done = states.filter((state) => state.status === "ok").length;
  const failed = states.filter((state) => state.status === "error").length;
  const running = states.filter((state) => state.status === "running").length;
  const queued = states.filter((state) => state.status === "queued").length;
  const head = `Subagents: ${done} of ${states.length}, up to ${limits.concurrency} at once, ${formatSeconds(elapsedMs)}.`;
  const tail = [
    running > 0 ? `${running} running` : "",
    queued > 0 ? `${queued} queued` : "",
    failed > 0 ? `${failed} failed` : "",
  ]
    .filter(Boolean)
    .join(", ");
  const lines = states.map((state) => {
    const where = state.status === "running" && state.activity ? ` · ${state.activity}` : "";
    const ms = state.ms === undefined ? "" : ` · ${formatSeconds(state.ms)}`;
    return `${state.index + 1}. ${state.agent}${shortModel(state.model)} · ${STATUS_WORD[state.status]}${ms}${where}`;
  });
  return [`${head}${tail ? ` ${tail[0].toUpperCase()}${tail.slice(1)}` : ""}`, ...lines].join("\n");
}

export function snapshot(states) {
  const clip = (text, limit) =>
    text === undefined ? undefined : text.length > limit ? `${text.slice(0, limit)}…` : text;
  return states.map((state) => ({
    ...state,
    task: clip(state.task, 400) ?? "",
    ...(state.output === undefined ? {} : { output: clip(state.output, 400) }),
    ...(state.error === undefined ? {} : { error: clip(state.error, 400) }),
    ...(state.actions === undefined
      ? {}
      : { actions: state.actions.slice(-ACTION_LIMIT).map((action) => clip(action, ACTION_CHARS) ?? "") }),
  }));
}

export function renderReport(states, limits, elapsedMs) {
  const ok = states.filter((state) => state.status === "ok").length;
  const failed = states.length - ok;
  const head = [
    `Subagents: ${states.length} task(s), up to ${limits.concurrency} at once, ${formatSeconds(elapsedMs)}.`,
    ok === states.length ? "All completed." : `${ok} completed, ${failed} without a result.`,
  ].join(" ");
  const hint =
    `\n\n… (truncated at ${OUTPUT_LIMIT} characters: the child wrote more. ` +
    "The full text is not here — ask the child for a shorter summary or rerun the task with an explicit brief limit.)";
  const body = states.map((state) => {
    const heading = `${state.index + 1}. ${state.agent}${shortModel(state.model)} · ${STATUS_WORD[state.status]}${state.ms === undefined ? "" : ` · ${formatSeconds(state.ms)}`}`;
    const text = state.status === "ok" ? (state.output ?? "") : (state.error ?? state.output ?? "");
    const clipped = text.length > OUTPUT_LIMIT ? `${text.slice(0, OUTPUT_LIMIT)}${hint}` : text;
    return `### ${heading}\n${clipped || "(empty)"}`;
  });
  return [head, ...body].join("\n\n");
}

function formatSeconds(ms) {
  return `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)}s`;
}

function runChild(options) {
  const { spec, task, model, cwd, signal, timeoutMs, childBridge, onActivity } = options;
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "icarus-subagent-"));
  const promptFile = path.join(tmpDir, "system.md");
  fs.writeFileSync(promptFile, spec.systemPrompt, { encoding: "utf8", mode: 0o600 });

  return new Promise((resolve) => {
    let answer = "";
    let stderr = "";
    let stopReason = "";
    let errorMessage = "";
    let timedOut = false;
    let aborted = false;
    let settled = false;
    let buffer = "";
    let child;

    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      signal?.removeEventListener("abort", onAbort);
      try {
        fs.rmSync(tmpDir, { recursive: true, force: true });
      } catch {
        /* ignore */
      }
      resolve(result);
    };
    const onAbort = () => {
      aborted = true;
      killChild(child);
    };
    const timeout = setTimeout(() => {
      timedOut = true;
      killChild(child);
    }, timeoutMs);
    timeout.unref?.();

    const processLine = (line) => {
      if (!line.trim()) return;
      let event;
      try {
        event = JSON.parse(line);
      } catch {
        return;
      }
      if (event.type === "tool_execution_start" && typeof event.toolName === "string") {
        onActivity(activityOf(event.toolName, event.args));
        return;
      }
      if (event.type !== "message_end" || !event.message) return;
      const message = event.message;
      if (message.role !== "assistant") return;
      if (message.stopReason) stopReason = message.stopReason;
      if (message.errorMessage) errorMessage = message.errorMessage;
      const text = textOfContent(message.content).trim();
      if (text) answer = text;
    };

    try {
      const invocation = piInvocation();
      const args = [...invocation.args, ...buildChildArgs({ spec, model, systemPromptFile: promptFile, childBridge }), "--", task];
      child = spawn(invocation.command, args, {
        cwd,
        shell: false,
        stdio: ["ignore", "pipe", "pipe"],
        env: {
          ...process.env,
          [DEPTH_ENV]: "1",
          ICARUS_SUBAGENT_TOOLS: spec.tools.join(","),
        },
      });
    } catch (error) {
      finish({ status: "error", output: "", error: `failed to start: ${String(error)}` });
      return;
    }

    child.stdout?.on("data", (chunk) => {
      buffer += chunk.toString("utf8");
      const lines = buffer.split("\n");
      buffer = lines.pop() ?? "";
      for (const line of lines) processLine(line);
    });
    child.stderr?.on("data", (chunk) => {
      stderr = (stderr + chunk.toString("utf8")).slice(-4000);
    });
    child.on("error", (error) => {
      finish({ status: "error", output: answer, error: `process did not start: ${error.message}` });
    });
    child.on("close", (code) => {
      if (buffer.trim()) processLine(buffer);
      if (timedOut) {
        finish({ status: "timeout", output: answer, error: `did not finish within ${Math.round(timeoutMs / 1000)} s` });
        return;
      }
      if (aborted) {
        finish({ status: "error", output: answer, error: "stopped" });
        return;
      }
      if (stopReason === "error" || stopReason === "aborted") {
        finish({ status: "error", output: answer, error: errorMessage || stopReason });
        return;
      }
      if (code !== 0 && code !== null) {
        const reason = stderr.trim().split("\n").slice(-3).join(" ");
        finish({ status: "error", output: answer, error: reason || `pi exited with code ${code}` });
        return;
      }
      if (!answer.trim()) {
        finish({
          status: "error",
          output: "",
          error: stderr.trim().split("\n").slice(-3).join(" ") || "empty answer",
        });
        return;
      }
      finish({ status: "ok", output: answer });
    });

    if (signal?.aborted) onAbort();
    else signal?.addEventListener("abort", onAbort, { once: true });
  });
}

const slots = { active: 0, waiting: [] };

function acquireSlot() {
  return new Promise((resolve) => {
    const grant = () => {
      slots.active += 1;
      let released = false;
      resolve(() => {
        if (released) return;
        released = true;
        slots.active -= 1;
        slots.waiting.shift()?.();
      });
    };
    if (slots.active < MAX_CONCURRENCY) grant();
    else slots.waiting.push(grant);
  });
}

export async function runPool(total, limit, worker) {
  const lanes = Math.max(1, Math.min(limit, total));
  let next = 0;
  const runners = Array.from({ length: lanes }, async () => {
    for (;;) {
      const index = next++;
      if (index >= total) return;
      await worker(index);
    }
  });
  await Promise.all(runners);
}

export default function (pi) {
  const depth = Number(process.env[DEPTH_ENV] ?? "0");
  if (Number.isFinite(depth) && depth > 0) return;

  const settings = readPluginSettings();

  pi.registerTool({
    name: "subagent",
    label: "Subagents",
    description: [
      "Delegate tasks to subagents: each works in its own pi process with its own context",
      "and returns only a report, so pages and conversations do not fill your context.",
      "The call blocks: no answer to the person is sent until all tasks finish.",
      `Tasks run in a queue, at most ${settings.concurrency} at once (cap ${MAX_CONCURRENCY}).`,
      `Roles: ${agentsLine()}.`,
      "The checker is an independent verifier: its job is to find an error in someone else's",
      "claim, not to retell it. Use it when the answer is expensive or a mistake is costly;",
      "give it the complete claim because it cannot see this conversation.",
      "A task may override its model with `model`: a tier name (fast, strong, check) or an",
      "explicit provider/id. By default fast uses model_fast, strong uses model_strong, check",
      "uses model_check, and an unset tier falls back to the parent model.",
      "A subagent cannot launch a subagent: there is no nesting.",
      "Every task must be self-contained: the child cannot see this conversation and does not",
      "know its context, so put everything it needs into `task` (what to find, where, what shape",
      "to return).",
      `Each task's report to the parent is capped at ${OUTPUT_LIMIT} characters: ask for a`,
      "summary rather than the full material, and suggest putting long data into a file and",
      "returning the path. A clipped report is marked; if you see the marker, the full answer is not",
      "here: rerun with a brief limit or ask for one small piece in a separate task.",
      "Do not split into trivia: every task is a separate model, tokens and time.",
    ].join(" "),
    parameters: {
      type: "object",
      properties: {
        tasks: {
          type: "array",
          description: `Tasks (up to ${settings.maxTasks}); order is kept, excess waits in the queue`,
          items: {
            type: "object",
            properties: {
              agent: {
                type: "string",
                description: `Agent name: ${Object.keys(AGENTS).join(", ")}`,
              },
              task: {
                type: "string",
                description: "Self-contained assignment: what to do and what result shape to return",
              },
              model: {
                type: "string",
                description: "Model for this task: a tier (fast, strong, check) or explicit provider/id",
              },
            },
            required: ["agent", "task"],
          },
        },
        concurrency: {
          type: "number",
          description: `How many tasks run at once (1-${MAX_CONCURRENCY}, default ${settings.concurrency})`,
        },
      },
      required: ["tasks"],
    },
    async execute(_toolCallId, params, signal, onUpdate, ctx) {
      const requested = (params.tasks ?? []).map((task) => ({
        agent: String(task.agent ?? ""),
        task: String(task.task ?? "").trim(),
        model: task.model === undefined ? undefined : String(task.model),
      }));
      const choices = requested.map((task) => taskModelOf(task.model));

      const problems = [];
      if (requested.length === 0) problems.push("no tasks were passed");
      if (requested.length > settings.maxTasks) {
        problems.push(`${requested.length} tasks passed, but at most ${settings.maxTasks} are accepted per call`);
      }
      requested.forEach((task, index) => {
        if (!agentNameOf(task.agent)) problems.push(`task ${index + 1}: no agent '${task.agent}'`);
        if (!task.task) problems.push(`task ${index + 1}: empty task`);
        if (choices[index].error) problems.push(`task ${index + 1}: ${choices[index].error}`);
      });
      if (problems.length > 0) {
        return {
          isError: true,
          content: [
            {
              type: "text",
              text: `Subagents were not started: ${problems.join("; ")}. Agents: ${agentsLine()}.`,
            },
          ],
          details: { error: problems.join("; "), subagents: [] },
        };
      }

      const concurrency = clamp(
        Number.isFinite(Number(params.concurrency)) ? Math.floor(Number(params.concurrency)) : settings.concurrency,
        1,
        MAX_CONCURRENCY,
      );
      const effective = { ...settings, concurrency };
      const startedAt = Date.now();
      const deadline = startedAt + settings.budgetMs;

      const states = requested.map((task, index) => ({
        index,
        agent: agentNameOf(task.agent) ?? task.agent,
        task: task.task,
        status: "queued",
      }));
      const childBridgePath = path.join(process.env.PI_CODING_AGENT_DIR || "/agent", "extensions", "subagents-child.ts");
      const childBridge = fs.existsSync(childBridgePath) ? childBridgePath : null;

      const controller = new AbortController();
      const onAbort = () => controller.abort();
      if (signal?.aborted) controller.abort();
      else signal?.addEventListener("abort", onAbort, { once: true });

      let lastProgress = 0;
      const pushProgress = (force = false) => {
        const now = Date.now();
        if (!force && now - lastProgress < PROGRESS_INTERVAL_MS) return;
        lastProgress = now;
        onUpdate?.({
          content: [{ type: "text", text: renderProgress(states, effective, now - startedAt) }],
          details: {
            subagents: snapshot(states),
            concurrency: effective.concurrency,
            total: states.length,
            elapsedMs: now - startedAt,
          },
        });
      };

      const modelFor = (spec, override) => {
        if (override) return override;
        const configured = {
          fast: settings.modelFast,
          strong: settings.modelStrong,
          check: settings.modelCheck,
        }[spec.tier];
        if (configured) return configured;
        const evalDefault = process.env.ICARUS_SUBAGENT_DEFAULT_MODEL?.trim();
        if (evalDefault) return evalDefault;
        const fromCtx = ctx?.model ? `${ctx.model.provider}/${ctx.model.id}` : "";
        return fromCtx || undefined;
      };

      const plan = requested.map((task) => {
        const base = AGENTS[agentNameOf(task.agent) ?? ""];
        const choice = taskModelOf(task.model);
        const spec = choice.tier ? { ...base, tier: choice.tier } : base;
        return { spec, model: modelFor(spec, choice.model) };
      });
      plan.forEach((entry, index) => {
        states[index].model = entry.model;
      });

      pushProgress(true);
      await runPool(states.length, effective.concurrency, async (index) => {
        const state = states[index];
        const spec = plan[index].spec;
        if (controller.signal.aborted) {
          state.status = "aborted";
          return;
        }
        if (Date.now() > deadline) {
          state.status = "skipped";
          state.error = `did not start before the total budget of ${Math.round(settings.budgetMs / 1000)} s`;
          return;
        }

        const release = await acquireSlot();
        if (controller.signal.aborted) {
          release();
          state.status = "aborted";
          return;
        }
        state.status = "running";
        state.startedAt = Date.now();
        pushProgress(true);

        let result;
        try {
          result = await runChild({
            spec,
            task: state.task,
            model: plan[index].model,
            cwd: ctx?.cwd || process.cwd(),
            signal: controller.signal,
            timeoutMs: settings.taskTimeoutMs,
            childBridge,
            onActivity: (activity) => {
              state.activity = activity;
              if (rememberAction((state.actions ??= []), activity)) {
                state.actionsTotal = (state.actionsTotal ?? 0) + 1;
              }
              pushProgress();
            },
          });
        } finally {
          release();
        }

        state.ms = Date.now() - (state.startedAt ?? Date.now());
        state.activity = undefined;
        if (controller.signal.aborted) state.status = "aborted";
        else if (result.status === "timeout") {
          state.status = "error";
          state.error = `timeout: ${result.error ?? ""}`.trim();
          state.output = result.output.slice(0, OUTPUT_LIMIT);
        } else if (result.status === "error") {
          state.status = "error";
          state.error = result.error;
          state.output = result.output.slice(0, OUTPUT_LIMIT);
        } else {
          state.status = "ok";
          state.output = result.output;
        }
        pushProgress(true);
      });

      signal?.removeEventListener("abort", onAbort);
      for (const state of states) if (state.status === "queued") state.status = "skipped";

      const elapsedMs = Date.now() - startedAt;
      const stopped = states.some((state) => state.status === "aborted");
      const text = renderReport(states, effective, elapsedMs);
      const details = {
        subagents: snapshot(states),
        concurrency: effective.concurrency,
        total: states.length,
        elapsedMs,
      };
      if (stopped) {
        return {
          isError: true,
          content: [
            {
              type: "text",
              text: `Subagents stopped after ${states.filter((state) => state.status === "ok").length} of ${states.length}.\n\n${text}`,
            },
          ],
          details,
        };
      }
      return { content: [{ type: "text", text }], details };
    },
  });
}
