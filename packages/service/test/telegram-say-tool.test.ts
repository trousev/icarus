// Icarus's tool telegram_say: the agent decides that the conversation must live in Telegram,
// and the request goes to the service, which owns the bot (see telegram/notify.ts).
import test from 'node:test';
import assert from 'node:assert/strict';
import registerTelegramSay, { sayInTelegram, telegramSayText } from '../../extensions/telegram-say.ts';

const ENV = { serviceUrl: 'http://icarus:8080/', userId: 'probe', conversationId: 'web-task-1' };

/** The service's answer is a stub: we check what went out, not Telegram itself. */
function stubFetch(
  payload: unknown,
  options: { status?: number } = {},
): { calls: Array<{ url: string; body: Record<string, unknown> }>; fetch: typeof fetch } {
  const calls: Array<{ url: string; body: Record<string, unknown> }> = [];
  const impl = (async (url: string | URL, init?: RequestInit) => {
    calls.push({ url: String(url), body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown> });
    return new Response(JSON.stringify(payload), { status: options.status ?? 200 });
  }) as unknown as typeof fetch;
  return { calls, fetch: impl };
}

test('the request goes to the service with the conversation and the text', async () => {
  const { calls, fetch } = stubFetch({ ok: true, created: true, topic: 'Утренняя сводка' });

  const result = await sayInTelegram({ text: '  Собрал сводку.  ', topic: ' Утренняя сводка ' }, ENV, fetch);

  assert.deepEqual(result, { ok: true, created: true, topic: 'Утренняя сводка' });
  assert.equal(calls[0]?.url, 'http://icarus:8080/telegram/say', 'хвостовые слэши не двоятся');
  assert.deepEqual(calls[0]?.body, {
    user: 'probe',
    conversation: 'web-task-1',
    text: 'Собрал сводку.',
    topic: 'Утренняя сводка',
  });
});

test('without a topic name the field is not sent at all', async () => {
  const { calls, fetch } = stubFetch({ ok: true, created: false, topic: 'Сводка' });

  await sayInTelegram({ text: 'Привет' }, ENV, fetch);

  assert.deepEqual(calls[0]?.body, { user: 'probe', conversation: 'web-task-1', text: 'Привет' });
});

test('nothing is sent when the service or the conversation is unknown', async () => {
  const { calls, fetch } = stubFetch({ ok: true });

  const noUrl = await sayInTelegram({ text: 'Привет' }, { userId: 'probe', conversationId: 'web-1' }, fetch);
  assert.equal(noUrl.ok, false);
  assert.match(noUrl.ok ? '' : noUrl.error, /ICARUS_SERVICE_URL/);

  const noConversation = await sayInTelegram({ text: 'Привет' }, { ...ENV, conversationId: '' }, fetch);
  assert.equal(noConversation.ok, false);
  assert.match(noConversation.ok ? '' : noConversation.error, /ICARUS_CONVERSATION_ID/);

  const empty = await sayInTelegram({ text: '   ' }, ENV, fetch);
  assert.equal(empty.ok, false);
  assert.deepEqual(calls, [], 'в телеграм ничего не ушло');
});

test('the service\'s refusal is passed on in words, not as "HTTP 502"', async () => {
  const { fetch } = stubFetch(
    { error: { message: 'человек ещё не писал боту в личку — начать переписку не с чего' } },
    { status: 502 },
  );

  const result = await sayInTelegram({ text: 'Привет' }, ENV, fetch);

  assert.equal(result.ok, false);
  assert.match(result.ok ? '' : result.error, /не писал боту/);
});

test('an unreachable service is an honest "Telegram didn\'t answer"', async () => {
  const failing = (async () => {
    throw new Error('connect ECONNREFUSED');
  }) as unknown as typeof fetch;

  const result = await sayInTelegram({ text: 'Привет' }, ENV, failing);

  assert.equal(result.ok, false);
  assert.match(result.ok ? '' : result.error, /ECONNREFUSED/);
});

test('what the model reads differs between a move and a message in an existing topic', () => {
  const moved = telegramSayText({ ok: true, created: true, topic: 'Сводка' });
  assert.match(moved, /разговор переехал/);
  assert.match(moved, /Сводка/);

  const existing = telegramSayText({ ok: true, created: false, topic: 'Сводка' });
  assert.match(existing, /уже живёт/);

  const failed = telegramSayText({ ok: false, error: 'телеграм-бот не поднят' });
  assert.match(failed, /не вышло/);
  assert.match(failed, /бот не поднят/);
});

test('the extension registers the tool and in Icarus\'s hands asks the service', async () => {
  const tools: Array<{
    name: string;
    execute: (id: string, params: { text: string; topic?: string }) => Promise<{ content: Array<{ text: string }> }>;
  }> = [];
  registerTelegramSay({ registerTool: (tool: unknown) => tools.push(tool as never) } as never);
  assert.deepEqual(tools.map((tool) => tool.name), ['telegram_say']);

  const saved = {
    service: process.env.ICARUS_SERVICE_URL,
    user: process.env.ICARUS_USER_ID,
    conversation: process.env.ICARUS_CONVERSATION_ID,
    fetch: globalThis.fetch,
  };
  const { calls, fetch } = stubFetch({ ok: true, created: true, topic: 'Утренняя сводка' });
  process.env.ICARUS_SERVICE_URL = 'http://icarus:8080/';
  process.env.ICARUS_USER_ID = 'probe';
  process.env.ICARUS_CONVERSATION_ID = 'web-task-1';
  globalThis.fetch = fetch;
  try {
    const result = await tools[0]!.execute('call-1', { text: 'Собрал сводку.' });
    assert.match(result.content[0]!.text, /разговор переехал в топик «Утренняя сводка»/);
    assert.equal(calls[0]?.body.conversation, 'web-task-1');
  } finally {
    globalThis.fetch = saved.fetch;
    if (saved.service === undefined) delete process.env.ICARUS_SERVICE_URL;
    else process.env.ICARUS_SERVICE_URL = saved.service;
    if (saved.user === undefined) delete process.env.ICARUS_USER_ID;
    else process.env.ICARUS_USER_ID = saved.user;
    if (saved.conversation === undefined) delete process.env.ICARUS_CONVERSATION_ID;
    else process.env.ICARUS_CONVERSATION_ID = saved.conversation;
  }
});
