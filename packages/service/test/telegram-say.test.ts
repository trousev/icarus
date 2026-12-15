// A conversation the person didn't start: the agent decided that it must live in Telegram,
// and the bot says the first word there. The place is made by the bot — a topic of its own —
// and bound to the conversation, so the person's reply returns into the same session.
//
// No network and no Docker here: the Bot API, the registry and the pi session are stubs.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { TelegramBot } from '../src/telegram/bot.ts';
import { TelegramApi, TelegramError, type TelegramUpdate } from '../src/telegram/api.ts';
import { privateChatOf, rememberPrivateChat } from '../src/telegram/destination.ts';
import { createChatRecord, findChatRecord, readChats } from '../src/sessions/chats.ts';
import { userPaths } from '../src/config.ts';
import { makeConfig, probe } from './fixtures.ts';


/** Telegram through the eyes of a test: topics are created, messages are stored, edits are applied. */
function fakeApi(options: { topics?: boolean } = {}) {
  const state = {
    sent: [] as Array<{ chatId: number; text: string; threadId: number | null; parseMode: string | null }>,
    created: [] as Array<{ chatId: number; name: string }>,
    renames: [] as Array<{ chatId: number; threadId: number; name: string }>,
    actions: [] as string[],
    nextThread: 500,
  };
  const api = {
    async sendMessage(
      chatId: number,
      text: string,
      threadId: number | null = null,
      _anchor?: number,
      sendOptions: { parseMode?: string } = {},
    ) {
      state.sent.push({ chatId, text, threadId, parseMode: sendOptions.parseMode ?? null });
      return { message_id: state.sent.length, message_thread_id: threadId };
    },
    async createForumTopic(chatId: number, name: string) {
      if (options.topics === false) throw new TelegramError('Bad Request: the chat is not a forum', 400);
      state.nextThread += 1;
      state.created.push({ chatId, name });
      return { message_thread_id: state.nextThread, name };
    },
    async editForumTopic(chatId: number, threadId: number, name: string) {
      state.renames.push({ chatId, threadId, name });
    },
    async sendChatAction(_chatId: number, action = 'typing') {
      state.actions.push(action);
    },
    async setMessageReaction() {},
  } as unknown as TelegramApi;
  return { api, state };
}

test('Bot API: a topic is created by a call with the chat and the name', async () => {
  const calls: Array<{ url: string; body: Record<string, unknown> }> = [];
  const impl = (async (url: string | URL, init?: RequestInit) => {
    calls.push({ url: String(url), body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown> });
    return new Response(JSON.stringify({ ok: true, result: { message_thread_id: 501, name: 'Сводка' } }), {
      status: 200,
    });
  }) as unknown as typeof fetch;
  const api = new TelegramApi('TOKEN', { fetch: impl, baseUrl: 'https://tg.test' });

  const topic = await api.createForumTopic(42, 'Сводка');

  assert.equal(topic.message_thread_id, 501);
  assert.equal(calls[0]?.url, 'https://tg.test/botTOKEN/createForumTopic');
  assert.deepEqual(calls[0]?.body, { chat_id: 42, name: 'Сводка' });
});

function makeConfigForTelegram() {
  return makeConfig({ telegram: { token: 'bot-token', mapping: { trousev: 'probe' } } });
}

test('the bot creates a topic itself and says the first word in it', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), {
    title: 'Утренняя сводка',
    task: { id: 'task-1', name: 'Утренняя сводка' },
  });
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  const outcome = await bot.notify(user, {
    conversationId: chat.conversationId ?? chat.id,
    text: 'Доброе утро! Собрал сводку по проекту X.',
  });

  assert.equal(outcome.ok, true);
  assert.deepEqual(state.created, [{ chatId: 42, name: 'Утренняя сводка' }], 'топик завёл сам бот');
  assert.equal(state.sent.length, 1, 'первое сообщение — одно');
  assert.equal(state.sent[0]?.chatId, 42);
  assert.equal(state.sent[0]?.threadId, state.nextThread, 'сообщение легло в новый топик');
  assert.match(String(state.sent[0]?.text), /Собрал сводку/);
  // The place is remembered in the registry: the reply must find the conversation, not the topic number.
  assert.deepEqual(findChatRecord(config, user, chat.id)?.telegram, {
    chatId: 42,
    threadId: state.nextThread,
  });
  assert.equal(findChatRecord(config, user, chat.id)?.topicTitle, 'Утренняя сводка');
});

test('the second message goes into the same topic, without a second one', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), { title: 'Сводка' });
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  await bot.notify(user, { conversationId: chat.id, text: 'Первое' });
  const second = await bot.notify(user, { conversationId: chat.id, text: 'Второе' });

  assert.equal(state.created.length, 1, 'второй топик не заводится');
  assert.equal(second.ok, true);
  assert.equal(second.ok && second.created, false, 'второй раз — уже не переезд');
  assert.equal(state.sent.at(-1)?.text, 'Второе');
  assert.equal(state.sent.at(-1)?.threadId, state.nextThread);
});

test('a custom topic name is used instead of the conversation title', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), { title: 'Новый чат' });
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  await bot.notify(user, { conversationId: chat.id, text: 'Тут', topic: 'Сводка по X' });

  assert.deepEqual(state.created, [{ chatId: 42, name: 'Сводка по X' }]);
});

test('without a private chat the bot honestly refuses to start the conversation', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), { title: 'Сводка' });
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  const outcome = await bot.notify(user, { conversationId: chat.id, text: 'Привет' });

  assert.equal(outcome.ok, false);
  assert.match(outcome.ok ? '' : outcome.error, /не писал боту/);
  assert.deepEqual(state.created, [], 'топик не создаётся, если некуда');
  assert.equal(readChats(config, user)[0]?.telegram, undefined, 'место не появилось');
});

test('topics are off — the refusal names BotFather, not a Telegram error', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), { title: 'Сводка' });
  const { api, state } = fakeApi({ topics: false });
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  const outcome = await bot.notify(user, { conversationId: chat.id, text: 'Привет' });

  assert.equal(outcome.ok, false);
  assert.match(outcome.ok ? '' : outcome.error, /BotFather/);
  assert.match(outcome.ok ? '' : outcome.error, /not a forum/);
  assert.equal(state.sent.length, 0, 'в пустоту не пишем');
});

test('an unknown conversation is not moved into a topic', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  const outcome = await bot.notify(user, { conversationId: 'web-нет', text: 'Привет' });

  assert.equal(outcome.ok, false);
  assert.match(outcome.ok ? '' : outcome.error, /не нашёлся/);
  assert.deepEqual(state.created, []);
});

test('an empty message is refused before Telegram is bothered', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), { title: 'Сводка' });
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, {} as never, { api, editIntervalMs: 0 });

  const outcome = await bot.notify(user, { conversationId: chat.id, text: '   ' });

  assert.equal(outcome.ok, false);
  assert.deepEqual(state.created, []);
  assert.deepEqual(state.sent, []);
});

test('the private chat is remembered while the person writes, and only private ones', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  assert.equal(privateChatOf(config, user), null, 'пока не писали — адреса нет');

  const { api } = fakeApi();
  const bot = new TelegramBot(config, registryStub() as never, {
    api,
    editIntervalMs: 0,
    actionGapMs: 0,
    actionIntervalMs: 3_600_000,
  });

  // A group message must not become the address: the task run would go into someone else's chat.
  await bot.handleUpdate(groupUpdate('привет'));
  assert.equal(privateChatOf(config, user), null);

  await bot.handleUpdate(messageUpdate('привет'));
  assert.equal(privateChatOf(config, user), 42);
  assert.equal(fs.existsSync(userPaths(config, user).telegramChat), true);
});

test('the person\'s reply in that topic returns to the very same conversation', async () => {
  const config = makeConfigForTelegram();
  const user = probe('probe');
  rememberPrivateChat(config, user, 42);
  const chat = createChatRecord(config, user, 'talk', new Date('2026-12-15T07:00:00Z'), { title: 'Утренняя сводка' });
  const moved = chat.conversationId ?? chat.id;
  const { api, state } = fakeApi();
  const bot = new TelegramBot(config, registryStub() as never, {
    api,
    editIntervalMs: 0,
    actionGapMs: 0,
    actionIntervalMs: 3_600_000,
  });

  const outcome = await bot.notify(user, { conversationId: moved, text: 'Сводка готова' });
  assert.equal(outcome.ok, true);
  const threadId = outcome.ok ? outcome.threadId : 0;

  // The person answers in the topic the bot made: the reply must land in the same pi session.
  await bot.handleUpdate(messageUpdate('спасибо, посмотрю', threadId));
  assert.equal(acquired.at(-1), moved, 'ответ ушёл в переехавший разговор, а не в новый');
  assert.equal(state.sent.at(-1)?.threadId, threadId, 'ответ вернулся в тот же топик');
});

// --- fixtures ----------------------------------------------------------------

/** Conversation ids the registry was asked to raise: the routing is what we check. */
const acquired: string[] = [];

function fakeSession() {
  const listeners = new Set<(event: Record<string, unknown>) => void>();
  return {
    busy: false,
    async prompt() {
      for (const listener of listeners) {
        listener({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'Хорошо' } });
        listener({ type: 'agent_settled' });
      }
    },
    onEvent(listener: (event: Record<string, unknown>) => void) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

function registryStub() {
  return {
    acquire: async (_user: unknown, conversationId: string) => {
      acquired.push(conversationId);
      return fakeSession();
    },
    oneShot: async () => {
      throw new Error('модель не настроена');
    },
    bumpResources: () => 1,
  };
}

function messageUpdate(text: string, threadId?: number): TelegramUpdate {
  return {
    update_id: 1,
    message: {
      message_id: 10,
      chat: { id: 42, type: 'private' },
      from: { id: 7, username: 'trousev' },
      text,
      ...(threadId === undefined ? {} : { message_thread_id: threadId, is_topic_message: true }),
    },
  };
}

function groupUpdate(text: string): TelegramUpdate {
  return {
    update_id: 2,
    message: {
      message_id: 11,
      chat: { id: -100500, type: 'supergroup' },
      from: { id: 7, username: 'trousev' },
      text,
    },
  };
}
