// The child side of subagents: registers the service's bridged tools for a child pi process and
// restricts the active set to the role's allowlist. It does not touch the system prompt or the
// session: the parent sets both through the child's arguments and environment.
//
// Loaded only when ICARUS_SUBAGENT_DEPTH > 0; the host also passes this file to the parent pi,
// where it returns immediately.

import { readFileSync } from "node:fs";
import { request } from "node:http";

const SOCKET = process.env.ICARUS_BRIDGE_SOCKET ?? "";
const TOKEN = process.env.ICARUS_BRIDGE_TOKEN ?? "";
const SESSION_PATH = process.env.ICARUS_SESSION_PATH ?? "/agent/session.json";

function post(path, body) {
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

export default function (pi) {
  const depth = Number(process.env.ICARUS_SUBAGENT_DEPTH ?? "0");
  if (!Number.isFinite(depth) || depth <= 0) return;
  if (!SOCKET || !TOKEN) return;

  const allowed = (process.env.ICARUS_SUBAGENT_TOOLS ?? "")
    .split(",")
    .map((name) => name.trim())
    .filter((name) => name && name !== "subagent");

  let state = null;
  try {
    state = JSON.parse(readFileSync(SESSION_PATH, "utf8"));
  } catch {
    state = null;
  }
  for (const tool of state?.toolDefs ?? []) {
    if (!tool || typeof tool.name !== "string" || tool.name === "subagent") continue;
    pi.registerTool({
      name: tool.name,
      label: tool.name,
      description: tool.description,
      parameters: tool.schema ?? { type: "object", properties: {} },
      async execute(_id, params) {
        const result = await post(`/internal/tools/${encodeURIComponent(tool.name)}`, {
          token: TOKEN,
          arguments: params,
        });
        return { content: result.content ?? [], isError: Boolean(result.isError) };
      },
    });
  }

  const apply = () => {
    if (typeof pi.getAllTools !== "function" || typeof pi.setActiveTools !== "function") return;
    const available = new Set((pi.getAllTools() ?? []).map((tool) => tool.name));
    pi.setActiveTools(allowed.filter((name) => name !== "subagent" && available.has(name)));
  };
  pi.on("session_start", apply);
  pi.on("before_agent_start", apply);
}
