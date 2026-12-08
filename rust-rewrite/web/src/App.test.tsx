import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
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

test('показывает непрочитанный и работающий чат разными точками', async () => {
  route((url) => {
    if (url === '/api/chats') {
      return json([
        { id: 'c1', title: 'Рабочий', unread: false, working: true },
        { id: 'c2', title: 'Непрочитанный', unread: true, working: false },
      ]);
    }
    if (url === '/api/chats/c1') {
      return json({ id: 'c1', title: 'Рабочий', messages: [] });
    }
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  await screen.findByText('Непрочитанный');
  const working = document.querySelector('[data-chat-id="c1"] .chat-dot');
  const unread = document.querySelector('[data-chat-id="c2"] .chat-dot');
  expect(working).toHaveClass('is-working');
  expect(unread).toHaveClass('is-unread');
  expect(working).not.toHaveClass('is-unread');
});

test('рисует вложения и открывает картинку в просмотрщике', async () => {
  const images = [
    {
      id: 'a1',
      kind: 'image',
      name: 'dot.png',
      size: 68,
      mime: 'image/png',
      url: '/api/attachments/a1',
    },
    {
      id: 'a2',
      kind: 'image',
      name: 'dot2.png',
      size: 68,
      mime: 'image/png',
      url: '/api/attachments/a2',
    },
    {
      id: 'a3',
      kind: 'file',
      name: 'note.txt',
      size: 5,
      mime: 'text/plain',
      url: '/api/attachments/a3',
    },
  ];
  route((url) => {
    if (url === '/api/chats') return json([{ id: 'c1', title: 'Файлы', unread: false, working: false }]);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'Файлы',
        messages: [
          {
            role: 'user',
            text: 'смотри',
            ts: Date.now(),
            thinking: null,
            thinkingSeconds: null,
            tools: [],
            attachments: images,
          },
        ],
      });
    }
    if (url === '/api/chats/c1/read') return json({}, 204);
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  expect(await screen.findByText('note.txt')).toBeInTheDocument();
  expect(screen.getByText('5 Б')).toBeInTheDocument();
  expect(screen.getByRole('link', { name: 'Скачать note.txt' })).toHaveAttribute(
    'download',
    'note.txt',
  );
  fireEvent.click(screen.getByRole('button', { name: 'Открыть изображение: dot.png' }));
  const dialog = screen.getByRole('dialog', { name: 'Просмотр изображения' });
  expect(dialog).toBeInTheDocument();
  expect(within(dialog).getByText('1 / 2')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Следующее изображение' }));
  expect(within(dialog).getByText('2 / 2')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Закрыть просмотр' }));
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
});

test('загружает файл из композера и показывает его в реплике', async () => {
  const chats: { id: string; title: string; unread: boolean; working: boolean }[] = [];
  route((url, init) => {
    if (url === '/api/chats' && init?.method === 'POST') {
      chats.push({ id: 'c1', title: 'note.txt', unread: false, working: false });
      return json(chats[0], 201);
    }
    if (url === '/api/chats' && init?.method === undefined) return json(chats);
    if (url === '/api/chats/c1/attachments') {
      return json([
        {
          id: 'a1',
          kind: 'file',
          name: 'note.txt',
          size: 2,
          mime: 'text/plain',
          url: '/api/attachments/a1',
        },
      ]);
    }
    if (url === '/api/chats/c1/messages') {
      return sse('data: {"type":"delta","text":"ok"}\n\ndata: {"type":"done"}\n\n');
    }
    if (url === '/api/chats/c1/read') return json({}, 204);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'note.txt',
        messages: [
          {
            role: 'user',
            text: '',
            ts: Date.now(),
            thinking: null,
            thinkingSeconds: null,
            tools: [],
            attachments: [
              {
                id: 'a1',
                kind: 'file',
                name: 'note.txt',
                size: 2,
                mime: 'text/plain',
                url: '/api/attachments/a1',
              },
            ],
          },
          {
            role: 'assistant',
            text: 'ok',
            ts: Date.now(),
            thinking: null,
            thinkingSeconds: null,
            tools: [],
            attachments: [],
          },
        ],
      });
    }
    throw new Error(`неожиданный запрос ${url}`);
  });
  render(<App />);

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  const input = document.querySelector('input[type="file"]') as HTMLInputElement;
  const file = new File(['hi'], 'note.txt', { type: 'text/plain' });
  Object.defineProperty(input, 'files', { configurable: true, value: [file] });
  fireEvent.change(input);

  expect(await screen.findByText('note.txt')).toBeInTheDocument();
  const send = screen.getByRole('button', { name: 'Отправить сообщение' });
  expect(send).toBeEnabled();
  fireEvent.click(send);

  expect(await screen.findByText('ok')).toBeInTheDocument();
  expect(
    document.querySelector('.msg .msg-tile-file .msg-tile-file-name')?.textContent,
  ).toBe('note.txt');
});
