// The service entrance of a proactive Telegram message: POST /telegram/say.
//
// The agent in the container asks here (the telegram_say tool), and the bot — which lives in the
// service — makes the topic and writes. The test goes through a live HTTP server: it checks the
// path the container actually walks, including the refusal when the bot isn't up.
import test from 'node:test';
import assert from 'node:assert/strict';
import type { AddressInfo } from 'node:net';
import { createServer } from '../src/http/server.ts';
import type { IcarusConfig } from '../src/config.ts';
import type { TelegramNotifyInput, TelegramNotifyOutcome } from '../src/telegram/notify.ts';
import { makeConfig, probe } from './fixtures.ts';

async function withServer(
  options: {
    say?: (user: { id: string }, input: TelegramNotifyInput) => Promise<TelegramNotifyOutcome>;
  },
  handler: (base: string, config: IcarusConfig) => Promise<void>,
): Promise<void> {
  const config = makeConfig({ users: [probe('probe')] });
  const server = createServer(config, {} as never, {
    ...(options.say ? { telegramSay: options.say } : {}),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as AddressInfo;
  try {
    await handler(`http://127.0.0.1:${port}`, config);
  } finally {
    server.close();
  }
}

function say(base: string, body: unknown, method = 'POST'): Promise<Response> {
  return fetch(`${base}/telegram/say`, {
    method,
    headers: { 'content-type': 'application/json' },
    ...(method === 'POST' ? { body: JSON.stringify(body) } : {}),
  });
}

test('the agent asks for a topic and a message — the service passes the request to the bot', async () => {
  const seen: Array<{ user: string; input: TelegramNotifyInput }> = [];
  await withServer(
    {
      say: async (user, input) => {
        seen.push({ user: user.id, input });
        return { ok: true, chatId: 42, threadId: 501, created: true, topic: 'Утренняя сводка' };
      },
    },
    async (base) => {
      const response = await say(base, {
        user: 'probe',
        conversation: 'web-task-1',
        text: 'Доброе утро! Собрал сводку.',
        topic: 'Утренняя сводка',
      });
      assert.equal(response.status, 200);
      const body = (await response.json()) as Record<string, unknown>;
      assert.equal(body.ok, true);
      assert.equal(body.threadId, 501);
      assert.equal(body.created, true);
      assert.deepEqual(seen, [
        {
          user: 'probe',
          input: { conversationId: 'web-task-1', text: 'Доброе утро! Собрал сводку.', topic: 'Утренняя сводка' },
        },
      ]);
    },
  );
});

test('without a topic name the request goes through anyway', async () => {
  let got: TelegramNotifyInput | null = null;
  await withServer(
    {
      say: async (_user, input) => {
        got = input;
        return { ok: true, chatId: 42, threadId: 501, created: false, topic: 'Сводка' };
      },
    },
    async (base) => {
      const response = await say(base, { user: 'probe', conversation: 'web-task-1', text: 'Привет' });
      assert.equal(response.status, 200);
      assert.deepEqual(got, { conversationId: 'web-task-1', text: 'Привет' });
    },
  );
});

test('the bot is not up — an honest 503 instead of a silent nothing', async () => {
  await withServer({}, async (base) => {
    const response = await say(base, { user: 'probe', conversation: 'web-task-1', text: 'Привет' });
    assert.equal(response.status, 503);
    const body = (await response.json()) as { error: { message: string } };
    assert.match(body.error.message, /бот не поднят/);
  });
});

test('an empty message and an unnamed conversation are refused in words', async () => {
  await withServer({ say: async () => ({ ok: true, chatId: 42, threadId: 1, created: true, topic: 'x' }) }, async (base) => {
    const empty = await say(base, { user: 'probe', conversation: 'web-task-1', text: '   ' });
    assert.equal(empty.status, 400);
    assert.match(((await empty.json()) as { error: { message: string } }).error.message, /нечего писать/);

    const noConversation = await say(base, { user: 'probe', text: 'Привет' });
    assert.equal(noConversation.status, 400);
    assert.match(
      ((await noConversation.json()) as { error: { message: string } }).error.message,
      /какой разговор/,
    );
  });
});

test('an unknown person is not served', async () => {
  await withServer({ say: async () => ({ ok: true, chatId: 42, threadId: 1, created: true, topic: 'x' }) }, async (base) => {
    const response = await say(base, { user: 'никто', conversation: 'web-task-1', text: 'Привет' });
    assert.equal(response.status, 404);
  });
});

test('the bot\'s refusal reaches the agent as is', async () => {
  await withServer(
    {
      say: async () => ({ ok: false, error: 'человек ещё не писал боту в личку — начать переписку не с чего' }),
    },
    async (base) => {
      const response = await say(base, { user: 'probe', conversation: 'web-task-1', text: 'Привет' });
      assert.equal(response.status, 502);
      assert.match(
        ((await response.json()) as { error: { message: string } }).error.message,
        /не писал боту/,
      );
    },
  );
});

test('only POST: a GET on this route is not a request to write to the person', async () => {
  await withServer({ say: async () => ({ ok: true, chatId: 42, threadId: 1, created: true, topic: 'x' }) }, async (base) => {
    const response = await say(base, null, 'GET');
    assert.equal(response.status, 405);
  });
});
