// Icarus's tool: say something to the person in Telegram.
//
// Usually the person speaks first in Telegram, and the bot answers in the topic they wrote in.
// A task, though, runs in the panel: nobody wrote to the bot, and there is nothing to answer.
// So the agent decides for itself that this conversation must live in Telegram — the service
// creates a topic, binds the conversation to it and says the bot's first word there. From that
// moment the person's reply in the topic comes into the same conversation, and the panel keeps
// showing the same chat (see telegram/notify.ts and telegram/bot.ts on the service side).
//
// The service is the one who talks to Telegram: the keys, the private chat number and the
// topic live there. The container only asks, over the docker network, without a token.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

/** Everything the tool needs to know about itself: who is asking and from which conversation. */
export type TelegramSayEnv = {
  serviceUrl?: string;
  userId?: string;
  conversationId?: string;
};

export type TelegramSayInput = { text: string; topic?: string };

export type TelegramSayResult = { ok: true; created: boolean; topic: string } | { ok: false; error: string };

const REQUEST_TIMEOUT_MS = 30_000;

function trimmed(value: string | undefined): string {
  return (value ?? "").trim();
}

/**
 * A single request to the service. Kept as a pure function so tests can check both the
 * refusal without a configured address and what exactly goes over the wire.
 */
export async function sayInTelegram(
  input: TelegramSayInput,
  env: TelegramSayEnv,
  request: typeof fetch = fetch,
): Promise<TelegramSayResult> {
  const url = trimmed(env.serviceUrl).replace(/\/+$/, "");
  const userId = trimmed(env.userId);
  const conversationId = trimmed(env.conversationId);
  const text = trimmed(input.text);
  if (!text) return { ok: false, error: "Нечего писать: пустое сообщение." };
  if (!url) return { ok: false, error: "Телеграм недоступен: сервис не дал свой адрес (ICARUS_SERVICE_URL)." };
  if (!userId) return { ok: false, error: "Не знаю, кому писать: сервис не сказал, чья это сессия (ICARUS_USER_ID)." };
  if (!conversationId) {
    return { ok: false, error: "Не знаю, какой разговор переезжает: сервис не назвал его (ICARUS_CONVERSATION_ID)." };
  }

  let response: Response;
  try {
    response = await request(`${url}/telegram/say`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        user: userId,
        conversation: conversationId,
        text,
        ...(trimmed(input.topic) ? { topic: trimmed(input.topic) } : {}),
      }),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, error: `Телеграм не ответил: ${reason}` };
  }

  let payload: { ok?: unknown; created?: unknown; topic?: unknown; error?: { message?: unknown } };
  try {
    payload = (await response.json()) as typeof payload;
  } catch {
    return { ok: false, error: `Телеграм ответил непонятным (HTTP ${response.status}).` };
  }
  if (payload.ok !== true) {
    const message = typeof payload.error?.message === "string" ? payload.error.message : `HTTP ${response.status}`;
    return { ok: false, error: message };
  }
  return {
    ok: true,
    created: payload.created === true,
    topic: typeof payload.topic === "string" ? payload.topic : "",
  };
}

/** What the model reads as the outcome of its action. */
export function telegramSayText(result: TelegramSayResult): string {
  if (!result.ok) return `Написать в Телеграм не вышло: ${result.error}`;
  if (result.created) {
    return (
      `Написал человеку в Телеграм: разговор переехал в топик «${result.topic}». ` +
      "Дальше он отвечает там, и ответы продолжаются в этом же разговоре — отдельный чат в панели не нужен."
    );
  }
  return "Написал человеку в Телеграм — в топик, где этот разговор уже живёт.";
}

export default function (pi: ExtensionAPI) {
  pi.registerTool({
    name: "telegram_say",
    label: "Написать в Телеграм",
    description:
      "Написать человеку в Телеграм, не дожидаясь его вопроса. Разговор переезжает в отдельный " +
      "топик телеграма: бот пишет там первым, и дальше человек отвечает в нём — ответы приходят в " +
      "этот же разговор. Зови, когда результат нельзя оставить в панели: утренняя сводка, важное " +
      "напоминание — то, что человек должен увидеть сам. Пиши сразу то, что нужно сказать: " +
      "это и есть первое сообщение в телеграме.",
    parameters: Type.Object({
      text: Type.String({
        description: "Что написать человеку: это уйдёт первым сообщением в телеграм. Обычный текст с разметкой markdown.",
      }),
      topic: Type.Optional(
        Type.String({
          description:
            "Название топика, если разговора ещё нет в телеграме. По умолчанию — название разговора.",
        }),
      ),
    }),
    async execute(_id: string, params: { text: string; topic?: string }) {
      const result = await sayInTelegram(params, {
        serviceUrl: process.env.ICARUS_SERVICE_URL ?? process.env.ICARUS_SEARCH_URL,
        userId: process.env.ICARUS_USER_ID,
        conversationId: process.env.ICARUS_CONVERSATION_ID,
      });
      return { content: [{ type: "text" as const, text: telegramSayText(result) }], details: {} };
    },
  });
}
