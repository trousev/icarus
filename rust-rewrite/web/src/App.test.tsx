import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import App from './App';

// jsdom не приносит fetch: в тестах сеть задаём сами.
const fetchMock = jest.fn();

beforeEach(() => {
  fetchMock.mockReset();
  globalThis.fetch = fetchMock as unknown as typeof fetch;
});

const PLACEHOLDER = 'Напишите сообщение… Shift + Enter — новая строка';

function json(body: unknown, status = 200): Response {
  return {
    ok: status < 400,
    status,
    statusText: '',
    json: async () => body,
  } as unknown as Response;
}

function sse(raw: string): Response {
  const body = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(raw));
      controller.close();
    },
  });
  return { ok: true, status: 200, statusText: '', body } as unknown as Response;
}

function route(
  handler: (url: string, init?: RequestInit) => Response | Promise<Response>,
): void {
  fetchMock.mockImplementation((input: string, init?: RequestInit) => {
    const url = String(input);
    return handler(url, init);
  });
}

test('на пустой базе показывает приветствие и неактивную отправку', async () => {
  route(() => json([]));
  render(<App />);

  expect(await screen.findByRole('heading', { name: 'Чем помочь сегодня?' })).toBeInTheDocument();
  expect(screen.getByPlaceholderText(PLACEHOLDER)).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Отправить сообщение' })).toBeDisabled();
  expect(screen.queryByText('Недавние')).not.toBeInTheDocument();
});

test('загружает недавний чат и его ленту', async () => {
  route((url) => {
    if (url === '/api/chats') return json([{ id: 'c1', title: 'Дизайн-система Icarus' }]);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'Дизайн-система Icarus',
        messages: [
          { role: 'user', text: 'С чего начать?', ts: Date.UTC(2026, 0, 1, 20, 19) },
          { role: 'assistant', text: 'Начните с палитры.', ts: Date.UTC(2026, 0, 1, 20, 21) },
        ],
      });
    }
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  expect(await screen.findByText('С чего начать?')).toBeInTheDocument();
  expect(screen.getByText('Начните с палитры.')).toBeInTheDocument();
  expect(screen.getByText('Недавние')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Дизайн-система Icarus' })).toBeInTheDocument();
});

test('создаёт чат по первой реплике и показывает ответ', async () => {
  const chats: { id: string; title: string }[] = [];
  const now = Date.UTC(2026, 0, 1, 20, 19);
  route((url, init) => {
    if (url === '/api/chats' && init?.method === 'POST') {
      chats.push({ id: 'c1', title: 'привет' });
      return json(chats[0], 201);
    }
    if (url === '/api/chats') return json(chats);
    if (url === '/api/chats/c1/messages') {
      return sse(
        'data: {"type":"delta","text":"echo: "}\n\n' +
          'data: {"type":"delta","text":"привет"}\n\n' +
          'data: {"type":"done"}\n\n',
      );
    }
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'привет',
        messages: [
          { role: 'user', text: 'привет', ts: now },
          { role: 'assistant', text: 'echo: привет', ts: now + 1000 },
        ],
      });
    }
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  fireEvent.change(screen.getByPlaceholderText(PLACEHOLDER), { target: { value: 'привет' } });
  const send = screen.getByRole('button', { name: 'Отправить сообщение' });
  expect(send).toBeEnabled();
  fireEvent.click(send);

  expect(await screen.findByText('echo: привет')).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole('button', { name: 'Отправить сообщение' })).toBeDisabled());
  expect(screen.getByRole('button', { name: 'привет' })).toBeInTheDocument();
});

test('складывает thinking и инструменты в одну реплику', async () => {
  const chats: { id: string; title: string }[] = [];
  const now = Date.UTC(2026, 0, 1, 20, 19);
  route((url, init) => {
    if (url === '/api/chats' && init?.method === 'POST') {
      chats.push({ id: 'c1', title: 'Инструменты' });
      return json(chats[0], 201);
    }
    if (url === '/api/chats') return json(chats);
    if (url === '/api/chats/c1/messages') {
      return sse(
        'data: {"type":"thinking_delta","text":"Надо посмотреть."}\n\n' +
          'data: {"type":"delta","text":"Сейчас проверю."}\n\n' +
          'data: {"type":"tool_start","id":"t1","name":"bash","arg":"ls -la"}\n\n' +
          'data: {"type":"tool_end","id":"t1","result":"file.txt","is_error":false}\n\n' +
          'data: {"type":"delta","text":"Готово."}\n\n' +
          'data: {"type":"done"}\n\n',
      );
    }
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'Инструменты',
        messages: [
          {
            role: 'user',
            text: 'проверь',
            ts: now,
            thinking: null,
            thinkingSeconds: null,
            tools: [],
          },
          {
            role: 'assistant',
            text: 'Готово.',
            ts: now + 1000,
            thinking: 'Надо посмотреть.\n\nСейчас проверю.',
            thinkingSeconds: 2,
            tools: [
              {
                id: 't1',
                name: 'bash',
                arg: 'ls -la',
                status: 'ok',
                result: 'file.txt',
                error: null,
              },
            ],
          },
        ],
      });
    }
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  fireEvent.change(screen.getByPlaceholderText(PLACEHOLDER), { target: { value: 'проверь' } });
  fireEvent.click(screen.getByRole('button', { name: 'Отправить сообщение' }));

  expect(await screen.findByText('Размышляю')).toBeInTheDocument();
  expect(screen.getByText('bash')).toBeInTheDocument();
  expect(screen.getByText('ls -la')).toBeInTheDocument();
  expect(screen.getByText('2 с')).toBeInTheDocument();
  expect(document.querySelector('.tool-call-body')?.textContent).toBe(
    'Надо посмотреть.\n\nСейчас проверю.',
  );
  await waitFor(() =>
    expect(document.querySelector('.msg.assistant .msg-body')?.textContent?.trim()).toBe('Готово.'),
  );
});

test('рендерит markdown ответа, а не сырой текст', async () => {
  const markdown =
    '## Заголовок\n\n**жирный** и `код`\n\n' +
    '| A | B |\n|---|---|\n| 1 | 2 |\n\n' +
    '[ссылка](https://example.com)\n\n<script>alert(1)</script>';
  route((url) => {
    if (url === '/api/chats') return json([{ id: 'c1', title: 'Markdown' }]);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'Markdown',
        messages: [
          { role: 'user', text: 'покажи', ts: Date.now(), thinking: null, thinkingSeconds: null, tools: [] },
          {
            role: 'assistant',
            text: markdown,
            ts: Date.now(),
            thinking: null,
            thinkingSeconds: null,
            tools: [],
          },
        ],
      });
    }
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  expect(await screen.findByRole('heading', { name: 'Заголовок', level: 2 })).toBeInTheDocument();
  expect(screen.getByText('жирный').tagName).toBe('STRONG');
  expect(screen.getByText('код').tagName).toBe('CODE');
  expect(screen.getByRole('table')).toBeInTheDocument();
  const link = screen.getByRole('link', { name: 'ссылка' });
  expect(link).toHaveAttribute('href', 'https://example.com');
  expect(link).toHaveAttribute('target', '_blank');
  expect(link).toHaveAttribute('rel', 'noreferrer');
  expect(document.querySelector('.msg-body.markdown script')).toBeNull();
  expect(screen.getByText('<script>alert(1)</script>')).toBeInTheDocument();
});
