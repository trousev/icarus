// Расширение pi: после хода пишет снапшот истории в $ICARUS_HISTORY_PATH.
//
// Сервис читает файл после agent_settled и сохраняет его в PostgreSQL. Зависимостей нет:
// только node:fs. Без ICARUS_HISTORY_PATH расширение ничего не делает.

import { rename, writeFile } from "node:fs/promises";

export default function (pi: any) {
  pi.on("agent_before_settle", async (_event: unknown, ctx: any) => {
    const path = process.env.ICARUS_HISTORY_PATH;
    if (!path) return;
    // buildSessionProjection().messages — то же, что RPC get_messages, включая system.
    const { messages } = ctx.sessionManager.buildSessionProjection();
    const tmp = `${path}.tmp`;
    await writeFile(
      tmp,
      JSON.stringify({ sessionId: ctx.sessionManager.getSessionId(), messages }),
    );
    await rename(tmp, path);
  });
}
