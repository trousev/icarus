// The stock bridge: the only extension the service itself ships into a conversation.
//
// At load it seeds itself from /agent/session.json (written by the service before `docker run`),
// so the first turn needs no call and a dead service still gets a working prompt. From
// `before_agent_start`, once per run, it asks the service for the current turn: the prompt only
// when the hash changed, the tool set, the volatile context and the tool declarations. The tool
// set is added to pi's own active tools, never put in their place: pi keeps bash, read, write,
// edit and the rest.
//
// Tool handlers run in the service (D2): `execute` posts to /internal/tools/<name> over the
// unix socket only the containers have mounted, with the per-chat token.

import { readFileSync } from "node:fs";
import { request } from "node:http";

const SOCKET = process.env.ICARUS_BRIDGE_SOCKET ?? "";
const TOKEN = process.env.ICARUS_BRIDGE_TOKEN ?? "";
const SESSION_PATH = process.env.ICARUS_SESSION_PATH ?? "";

function post(path: string, body: unknown): Promise<any> {
  return new Promise((resolve, reject) => {
    const data = JSON.stringify(body);
    const call = request(
      {
        socketPath: SOCKET,
        path,
        method: "POST",
        headers: {
          "content-type": "application/json",
          "content-length": Buffer.byteLength(data),
        },
      },
      (response) => {
        let raw = "";
        response.setEncoding("utf8");
        response.on("data", (chunk) => (raw += chunk));
        response.on("end", () => {
          if (response.statusCode !== 200) {
            reject(new Error(`${path} answered ${response.statusCode}: ${raw}`));
            return;
          }
          try {
            resolve(JSON.parse(raw));
          } catch (error) {
            reject(error);
          }
        });
      },
    );
    call.on("error", reject);
    call.end(data);
  });
}

function seed(): any {
  if (!SESSION_PATH) return null;
  try {
    return JSON.parse(readFileSync(SESSION_PATH, "utf8"));
  } catch {
    return null;
  }
}

export default function (pi: any) {
  let state = seed();
  let context: string = state?.context ?? "";
  const registered = new Set<string>();
  // What the host declared on the last run: a plugin switched off takes its tool back, and pi's
  // own tools are never the host's to take back.
  let owned: string[] = [];

  function applyActive(turn: any) {
    const active = new Set(pi.getActiveTools());
    for (const name of owned) active.delete(name);
    owned = turn?.tools ?? [];
    for (const name of owned) active.add(name);
    pi.setActiveTools([...active]);
  }

  function declare(tools: any[] | undefined) {
    for (const tool of tools ?? []) {
      if (registered.has(tool.name)) continue;
      registered.add(tool.name);
      pi.registerTool({
        name: tool.name,
        label: tool.name,
        description: tool.description,
        parameters: tool.schema ?? { type: "object", properties: {} },
        async execute(_id: string, params: unknown) {
          const result = await post(`/internal/tools/${encodeURIComponent(tool.name)}`, {
            token: TOKEN,
            arguments: params,
          });
          // get_tools may probe a lazy collection (an MCP server) and cache its tools; refresh
          // the active set before the next model step so the discovered tool is callable now.
          if (tool.name === "get_tools" || tool.name === "get_tool_schema") {
            const next = await refresh();
            applyActive(next);
          }
          return { content: result.content ?? [], isError: Boolean(result.isError) };
        },
      });
    }
  }

  declare(state?.toolDefs);

  async function refresh(): Promise<any> {
    if (!SOCKET) return state;
    try {
      const turn = await post("/internal/turn", {
        token: TOKEN,
        hash: state?.promptHash ?? "",
      });
      state = {
        ...state,
        promptHash: turn.promptHash,
        prompt: turn.prompt !== undefined ? turn.prompt : state?.prompt,
        tools: turn.tools,
      };
      context = turn.context ?? "";
      declare(turn.toolDefs);
    } catch (error) {
      // A dead service must not kill the turn: the seeded prompt and the last tool set stand.
      console.error(`[icarus] ${error}`);
    }
    return state;
  }

  pi.on("before_agent_start", async () => {
    const turn = await refresh();
    // The host adds its tools to pi's own set instead of replacing it: the harness brings extras,
    // it does not take the builtin coding tools away.
    applyActive(turn);
    // Returned every run: without an override pi falls back to its own coding-assistant prompt.
    return { systemPrompt: turn?.prompt ?? "" };
  });

  pi.on("context", (event: any) => {
    if (!context) return;
    const messages = event.messages.slice();
    for (let index = messages.length - 1; index >= 0; index--) {
      const message = messages[index];
      if (message.role !== "user") continue;
      const parts = Array.isArray(message.content)
        ? message.content.slice()
        : [{ type: "text", text: String(message.content ?? "") }];
      parts.push({ type: "text", text: `<icarus-context>\n${context}\n</icarus-context>` });
      messages[index] = { ...message, content: parts };
      break;
    }
    return { messages };
  });
}
