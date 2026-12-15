// The service entrance for a proactive Telegram message: POST /telegram/say.
//
// Usually the person speaks first in Telegram, and the bot answers in a chat it already knows.
// Here it's the other way round: the agent in the container has decided by itself that the
// conversation must move to Telegram (the `telegram_say` tool) and asks the service. The bot
// lives in the service, and so does the knowledge of where to write: the container knows only
// its own conversation id.
//
// The entrance is internal, like /search: the pi container goes here over the docker network
// and doesn't need a token, while an accidentally exposed port still asks for one
// (see http/internal.ts).
import type { IncomingMessage, ServerResponse } from 'node:http';
import { findUser, type IcarusConfig, type UserConfig } from '../config.ts';
import { authorizeInternal } from '../http/internal.ts';
import { readJsonBody } from '../http/openai.ts';
import { errorBody } from '../http/sse.ts';
import { log } from '../log.ts';

/** What the agent asked for: which conversation to move and what to say. */
export type TelegramNotifyInput = {
  conversationId: string;
  text: string;
  /** The topic name when the conversation isn't in Telegram yet; by default — the chat title. */
  topic?: string;
};

/** What came of it: the place in Telegram and whether the bot had to create it. */
export type TelegramNotifyOutcome =
  | { ok: true; chatId: number; threadId: number; created: boolean; topic: string }
  | { ok: false; error: string };

export type TelegramNotifier = (user: UserConfig, input: TelegramNotifyInput) => Promise<TelegramNotifyOutcome>;

export type TelegramSayContext = {
  config: IcarusConfig;
  /** The bot's write. Absent — the bot isn't up (no token or mapping), and there's no one to send with. */
  say?: TelegramNotifier;
};

function json(res: ServerResponse, status: number, payload: unknown): void {
  res.writeHead(status, { 'content-type': 'application/json; charset=utf-8' });
  res.end(JSON.stringify(payload));
}

/**
 * 400 — nothing to send or no conversation; 401 — a foreign token from outside;
 * 404 — such a person isn't configured; 503 — the bot isn't up; 502 — Telegram refused.
 */
export async function handleTelegramSay(
  req: IncomingMessage,
  res: ServerResponse,
  ctx: TelegramSayContext,
): Promise<void> {
  if (req.method !== 'POST') {
    json(res, 405, errorBody(`телеграм-запись не умеет ${req.method}: нужен POST`, 'invalid_request_error'));
    return;
  }
  const denied = authorizeInternal(req, ctx.config);
  if (denied !== null) {
    json(res, 401, errorBody(denied, 'authentication_error'));
    return;
  }
  if (!ctx.say) {
    json(res, 503, errorBody('телеграм-бот не поднят: нет токена или маппинга', 'service_unavailable'));
    return;
  }

  let body: Record<string, unknown>;
  try {
    body = (await readJsonBody(req)) as Record<string, unknown>;
  } catch (error) {
    json(res, 400, errorBody(`не разобрал тело запроса: ${String(error)}`, 'invalid_request_error'));
    return;
  }

  const userId = String(body.user ?? '').trim();
  const conversationId = String(body.conversation ?? '').trim();
  const text = String(body.text ?? '').trim();
  const topic = String(body.topic ?? '').trim();
  if (!userId) {
    json(res, 400, errorBody('не сказано, кому писать: нужен user', 'invalid_request_error'));
    return;
  }
  if (!conversationId) {
    json(res, 400, errorBody('не сказано, какой разговор переезжает: нужен conversation', 'invalid_request_error'));
    return;
  }
  if (!text) {
    json(res, 400, errorBody('нечего писать: пустое сообщение', 'invalid_request_error'));
    return;
  }

  const user = findUser(ctx.config, userId);
  if (!user) {
    json(res, 404, errorBody(`пользователь ${userId} не заведён`, 'invalid_request_error'));
    return;
  }

  const outcome = await ctx.say(user, {
    conversationId,
    text,
    ...(topic ? { topic } : {}),
  });
  if (!outcome.ok) {
    // The refusal is honest and human-written (they never wrote to the bot / topics are off in
    // BotFather): the agent passes it on to the person as is.
    json(res, 502, errorBody(outcome.error, 'server_error'));
    return;
  }
  log.info('телеграм: разговор переехал по решению агента', {
    user: user.id,
    conversation: conversationId,
    chatId: outcome.chatId,
    threadId: outcome.threadId,
    created: outcome.created,
  });
  json(res, 200, {
    ok: true,
    chatId: outcome.chatId,
    threadId: outcome.threadId,
    created: outcome.created,
    topic: outcome.topic,
  });
}
