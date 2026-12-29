// The pi extension: after a turn it writes a history snapshot to $ICARUS_HISTORY_PATH.
//
// The service reads the file after agent_settled and saves it to PostgreSQL. No dependencies:
// only node:fs. Without ICARUS_HISTORY_PATH the extension does nothing.

import { rename, writeFile } from "node:fs/promises";

export default function (pi: any) {
  pi.on("agent_before_settle", async (_event: unknown, ctx: any) => {
    const path = process.env.ICARUS_HISTORY_PATH;
    if (!path) return;
    // buildSessionProjection().messages — the same as the get_messages RPC, including system.
    const { messages } = ctx.sessionManager.buildSessionProjection();
    const tmp = `${path}.tmp`;
    await writeFile(
      tmp,
      JSON.stringify({ sessionId: ctx.sessionManager.getSessionId(), messages }),
    );
    await rename(tmp, path);
  });
}
