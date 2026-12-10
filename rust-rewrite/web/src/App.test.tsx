import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router';
import App from './App';
import type { ProviderSummary } from './api';
import { setLocale } from './i18n';

// jsdom does not bring fetch: the tests set up the network themselves.
const fetchMock = jest.fn();

beforeEach(() => {
  fetchMock.mockReset();
  globalThis.fetch = fetchMock as unknown as typeof fetch;
});

// Some tests switch the interface language; the rest assert the Russian panel.
afterEach(() => setLocale('ru'));

const PLACEHOLDER = 'Напишите сообщение… Shift + Enter — новая строка';

const PROFILE = {
  id: 'u1',
  login: 'a.morozova',
  displayName: 'Анна Морозова',
  role: 'admin',
  telegram: 'anna_m',
  botLanguage: 'ru',
  uiLanguage: 'ru',
  avatarUrl: null as string | null,
  impersonating: null as {
    id: string;
    login: string;
    displayName: string;
  } | null,
};

function json(body: unknown, status = 200): Response {
  return {
    ok: status < 400,
    status,
    statusText: '',
    json: async () => JSON.parse(JSON.stringify(body)) as unknown,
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

function dragData(): DataTransfer {
  const store = new Map<string, string>();
  return {
    setData: (type: string, value: string) => {
      store.set(type, value);
    },
    getData: (type: string) => store.get(type) ?? '',
    clearData: () => store.clear(),
    setDragImage: () => undefined,
    effectAllowed: 'none',
    dropEffect: 'none',
    types: [],
    files: [],
    items: [],
  } as unknown as DataTransfer;
}

function route(
  handler: (url: string, init?: RequestInit) => Response | Promise<Response>,
  folders: { id: string; name: string }[] = [],
  profile: typeof PROFILE = PROFILE,
): void {
  fetchMock.mockImplementation((input: string, init?: RequestInit) => {
    const url = String(input);
    if (url === '/api/profile' && init?.method === undefined) return json(profile);
    if (url === '/api/folders' && init?.method === undefined) return json(folders);
    return handler(url, init);
  });
}

/// Renders the panel at a URL, the way a reload or a shared link opens it.
function renderPanel(path = '/'): { pathname: () => string } {
  const shown = { pathname: path };
  function Watch() {
    shown.pathname = useLocation().pathname;
    return null;
  }
  render(
    <MemoryRouter initialEntries={[path]}>
      <App />
      <Watch />
    </MemoryRouter>,
  );
  return { pathname: () => shown.pathname };
}

test('shows the welcome screen and a disabled send button on an empty database', async () => {
  route(() => json([]));
  renderPanel();

  expect(await screen.findByRole('heading', { name: 'Чем помочь сегодня?' })).toBeInTheDocument();
  expect(screen.getByPlaceholderText(PLACEHOLDER)).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Отправить сообщение' })).toBeDisabled();
  expect(screen.queryByText('Недавние')).not.toBeInTheDocument();
});

test('shows the personal settings a link names', async () => {
  route((url) => {
    if (url === '/api/chats') return json([]);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel('/settings/personal');

  expect(await screen.findByRole('heading', { name: 'Анна Морозова' })).toBeInTheDocument();
  expect(screen.getAllByText('Личные настройки')).toHaveLength(2);
  expect(panel.pathname()).toBe('/settings/personal');
});

test('shows the security section a link names', async () => {
  route((url) => {
    if (url === '/api/chats') return json([]);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel('/settings/security');

  expect(await screen.findByRole('heading', { name: 'Скоро' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: /Безопасность/ })).toHaveAttribute(
    'aria-current',
    'true',
  );
});

test('puts the chat a click opens into the URL', async () => {
  route((url) => {
    if (url === '/api/chats') return json([{ id: 'c1', title: 'Дизайн-система Icarus' }]);
    if (url === '/api/chats/c1') {
      return json({ id: 'c1', title: 'Дизайн-система Icarus', messages: [] });
    }
    if (url === '/api/chats/c1/read') return json({}, 204);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel();

  fireEvent.click(await screen.findByRole('button', { name: 'Дизайн-система Icarus' }));
  await waitFor(() => expect(panel.pathname()).toBe('/chats/c1'));
});

test('lands on the new chat screen for a path it does not know', async () => {
  route((url) => {
    if (url === '/api/chats') return json([]);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel('/no-such-screen');

  expect(await screen.findByRole('heading', { name: 'Чем помочь сегодня?' })).toBeInTheDocument();
  expect(panel.pathname()).toBe('/chats');
});

test('goes back to the new chat screen from a chat', async () => {
  route((url) => {
    if (url === '/api/chats') return json([{ id: 'c1', title: 'Дизайн-система Icarus' }]);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'Дизайн-система Icarus',
        messages: [{ role: 'user', text: 'С чего начать?', ts: Date.now() }],
      });
    }
    if (url === '/api/chats/c1/read') return json({}, 204);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel('/chats/c1');

  expect(await screen.findByText('С чего начать?')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Новый чат' }));

  await waitFor(() => expect(panel.pathname()).toBe('/chats'));
  expect(screen.getByRole('heading', { name: 'Чем помочь сегодня?' })).toBeInTheDocument();
  expect(screen.queryByText('С чего начать?')).not.toBeInTheDocument();
});

test('opens the chat a link names, with its feed', async () => {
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
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel('/chats/c1');

  expect(await screen.findByText('С чего начать?')).toBeInTheDocument();
  expect(screen.getByText('Начните с палитры.')).toBeInTheDocument();
  expect(screen.getByText('Недавние')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Дизайн-система Icarus' })).toBeInTheDocument();
});

test('creates a chat from the first message and shows the answer', async () => {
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
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  fireEvent.change(screen.getByPlaceholderText(PLACEHOLDER), { target: { value: 'привет' } });
  const send = screen.getByRole('button', { name: 'Отправить сообщение' });
  expect(send).toBeEnabled();
  fireEvent.click(send);

  expect(await screen.findByText('echo: привет')).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole('button', { name: 'Отправить сообщение' })).toBeDisabled());
  expect(screen.getByRole('button', { name: 'привет' })).toBeInTheDocument();
  expect(panel.pathname()).toBe('/chats/c1');
});

test('shows a refused turn as an error message in the feed', async () => {
  const chats: { id: string; title: string }[] = [];
  const now = Date.UTC(2026, 0, 1, 20, 19);
  route((url, init) => {
    if (url === '/api/chats' && init?.method === 'POST') {
      chats.push({ id: 'c1', title: 'ключ' });
      return json(chats[0], 201);
    }
    if (url === '/api/chats') return json(chats);
    if (url === '/api/chats/c1/messages') {
      return sse('data: {"type":"error","message":"401: the key is invalid"}\n\n');
    }
    if (url === '/api/chats/c1/read') return json({}, 204);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'ключ',
        messages: [
          { role: 'user', text: 'привет', ts: now, error: null },
          { role: 'assistant', text: '', ts: now + 1000, error: '401: the key is invalid' },
        ],
      });
    }
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  fireEvent.change(screen.getByPlaceholderText(PLACEHOLDER), { target: { value: 'привет' } });
  fireEvent.click(screen.getByRole('button', { name: 'Отправить сообщение' }));

  const failure = await screen.findByRole('alert');
  expect(failure).toHaveTextContent('401: the key is invalid');
  expect(failure).toHaveClass('msg-error');
});

test('folds thinking and tools into one message', async () => {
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
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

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

test('renders the answer markdown, not raw text', async () => {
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
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel('/chats/c1');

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

test('marks an unread and a working chat with different dots', async () => {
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
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByText('Непрочитанный');
  const working = document.querySelector('[data-chat-id="c1"] .chat-dot');
  const unread = document.querySelector('[data-chat-id="c2"] .chat-dot');
  expect(working).toHaveClass('is-working');
  expect(unread).toHaveClass('is-unread');
  expect(working).not.toHaveClass('is-unread');
});

test('draws attachments and opens an image in the viewer', async () => {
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
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel('/chats/c1');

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

test('uploads a file from the composer and shows it in the message', async () => {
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
            error: null,
          },
          {
            role: 'assistant',
            text: 'ok',
            ts: Date.now(),
            thinking: null,
            thinkingSeconds: null,
            tools: [],
            attachments: [],
            error: null,
          },
        ],
      });
    }
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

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

test('groups chats into pinned, folders and recent', async () => {
  const chats = [
    { id: 'p1', title: 'Закреплённый', pinned: true, folderId: null, unread: false, working: false },
    { id: 'f1c', title: 'В папке', pinned: false, folderId: 'f1', unread: false, working: false },
    { id: 'r1', title: 'Недавний', pinned: false, folderId: null, unread: false, working: false },
  ];
  route(
    (url) => {
      if (url === '/api/chats') return json(chats);
      if (url === '/api/chats/p1') {
        return json({ id: 'p1', title: 'Закреплённый', messages: [] });
      }
      throw new Error(`unexpected request ${url}`);
    },
    [{ id: 'f1', name: 'Дизайн' }],
  );
  renderPanel();

  expect(await screen.findByText('Закреплённый')).toBeInTheDocument();
  expect(screen.getByText('Закреплённые')).toBeInTheDocument();
  expect(screen.getByText('Дизайн')).toBeInTheDocument();
  expect(screen.getByText('В папке')).toBeInTheDocument();
  expect(screen.getByText('Недавние')).toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Дизайн' }));
  expect(screen.queryByText('В папке')).not.toBeInTheDocument();
  expect(screen.getByText('Закреплённый')).toBeInTheDocument();
});

test('pins a chat from the menu', async () => {
  const chat = {
    id: 'c1',
    title: 'Чат',
    pinned: false,
    folderId: null,
    unread: false,
    working: false,
  };
  route((url, init) => {
    if (url === '/api/chats') return json([chat]);
    if (url === '/api/chats/c1' && init?.method === 'PATCH') {
      const changes = JSON.parse(String(init.body)) as { pinned: boolean };
      return json({ ...chat, pinned: changes.pinned });
    }
    if (url === '/api/chats/c1') return json({ id: 'c1', title: 'Чат', messages: [] });
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByRole('button', { name: 'Чат' });
  fireEvent.click(screen.getByRole('button', { name: 'Действия с чатом: Чат' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Закрепить' }));

  await waitFor(() => expect(screen.getByText('Закреплённые')).toBeInTheDocument());
  const patch = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/chats/c1' &&
      (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(JSON.parse(String((patch?.[1] as RequestInit | undefined)?.body))).toEqual({
    pinned: true,
  });
});

test('creates a folder from the menu and moves a chat into it', async () => {
  const chat = {
    id: 'c1',
    title: 'Чат',
    pinned: false,
    folderId: null,
    unread: false,
    working: false,
  };
  route((url, init) => {
    if (url === '/api/chats') return json([chat]);
    if (url === '/api/folders' && init?.method === 'POST') {
      return json({ id: 'f1', name: 'Дизайн' }, 201);
    }
    if (url === '/api/chats/c1') return json({ id: 'c1', title: 'Чат', messages: [] });
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByRole('button', { name: 'Чат' });
  fireEvent.click(screen.getByRole('button', { name: 'Действия с чатом: Чат' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Переместить в папку' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Создать новую…' }));
  fireEvent.change(screen.getByLabelText('Название новой папки'), {
    target: { value: 'Дизайн' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Создать' }));

  await waitFor(() => expect(screen.getByText('Дизайн')).toBeInTheDocument());
  expect(screen.queryByText('Недавние')).not.toBeInTheDocument();
  const post = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/folders' &&
      (init as RequestInit | undefined)?.method === 'POST',
  );
  expect(JSON.parse(String((post?.[1] as RequestInit | undefined)?.body))).toEqual({
    name: 'Дизайн',
    chatId: 'c1',
  });
});

test('moves a chat into a folder and removes it from the folder', async () => {
  const chat = {
    id: 'c1',
    title: 'Чат',
    pinned: false,
    folderId: null as string | null,
    unread: false,
    working: false,
  };
  route(
    (url, init) => {
      if (url === '/api/chats') return json([chat]);
      if (url === '/api/chats/c1' && init?.method === 'PATCH') {
        const changes = JSON.parse(String(init.body)) as { folderId: string | null };
        chat.folderId = changes.folderId;
        return json({ ...chat, folderId: chat.folderId });
      }
      if (url === '/api/chats/c1') return json({ id: 'c1', title: 'Чат', messages: [] });
      throw new Error(`unexpected request ${url}`);
    },
    [{ id: 'f1', name: 'Дизайн' }],
  );
  renderPanel();

  await screen.findByRole('button', { name: 'Чат' });
  fireEvent.click(screen.getByRole('button', { name: 'Действия с чатом: Чат' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Переместить в папку' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Дизайн' }));

  await waitFor(() => expect(screen.queryByText('Недавние')).not.toBeInTheDocument());
  fireEvent.click(screen.getByRole('button', { name: 'Действия с чатом: Чат' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Убрать из папки' }));

  await waitFor(() => expect(screen.getByText('Недавние')).toBeInTheDocument());
  const patches = fetchMock.mock.calls.filter(
    ([url, init]) =>
      String(url) === '/api/chats/c1' &&
      (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(JSON.parse(String((patches[0]?.[1] as RequestInit | undefined)?.body))).toEqual({
    folderId: 'f1',
  });
  expect(JSON.parse(String((patches[1]?.[1] as RequestInit | undefined)?.body))).toEqual({
    folderId: null,
  });
});

test('drags a chat into a folder', async () => {
  const chat = {
    id: 'c1',
    title: 'Чат',
    pinned: false,
    folderId: null as string | null,
    unread: false,
    working: false,
  };
  route(
    (url, init) => {
      if (url === '/api/chats') return json([chat]);
      if (url === '/api/chats/c1' && init?.method === 'PATCH') {
        const changes = JSON.parse(String(init.body)) as { folderId: string | null };
        chat.folderId = changes.folderId;
        return json({ ...chat, folderId: chat.folderId });
      }
      if (url === '/api/chats/c1') return json({ id: 'c1', title: 'Чат', messages: [] });
      throw new Error(`unexpected request ${url}`);
    },
    [{ id: 'f1', name: 'Дизайн' }],
  );
  renderPanel();

  const row = await screen.findByRole('button', { name: 'Чат' });
  const data = dragData();
  fireEvent.dragStart(row, { dataTransfer: data });
  fireEvent.dragOver(screen.getByRole('button', { name: 'Дизайн' }), { dataTransfer: data });
  fireEvent.drop(screen.getByRole('button', { name: 'Дизайн' }), { dataTransfer: data });

  await waitFor(() => expect(screen.queryByText('Недавние')).not.toBeInTheDocument());
  const patch = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/chats/c1' &&
      (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(JSON.parse(String((patch?.[1] as RequestInit | undefined)?.body))).toEqual({
    folderId: 'f1',
  });
});

test('drags a chat from a folder into Recent', async () => {
  const chat = {
    id: 'c1',
    title: 'Чат',
    pinned: false,
    folderId: 'f1' as string | null,
    unread: false,
    working: false,
  };
  route(
    (url, init) => {
      if (url === '/api/chats') return json([chat]);
      if (url === '/api/chats/c1' && init?.method === 'PATCH') {
        const changes = JSON.parse(String(init.body)) as {
          pinned: boolean;
          folderId: string | null;
        };
        chat.folderId = changes.folderId;
        chat.pinned = changes.pinned;
        return json({ ...chat, folderId: chat.folderId, pinned: chat.pinned });
      }
      if (url === '/api/chats/c1') return json({ id: 'c1', title: 'Чат', messages: [] });
      throw new Error(`unexpected request ${url}`);
    },
    [{ id: 'f1', name: 'Дизайн' }],
  );
  renderPanel();

  const row = await screen.findByRole('button', { name: 'Чат' });
  const data = dragData();
  fireEvent.dragStart(row, { dataTransfer: data });
  const recent = screen.getByText('Недавние');
  fireEvent.dragOver(recent, { dataTransfer: data });
  fireEvent.drop(recent, { dataTransfer: data });

  await waitFor(() => expect(screen.getByText('Папка пуста')).toBeInTheDocument());
  expect(screen.getByText('Недавние')).toBeInTheDocument();
  const patch = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/chats/c1' &&
      (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(JSON.parse(String((patch?.[1] as RequestInit | undefined)?.body))).toEqual({
    pinned: false,
    folderId: null,
  });
});

test('drags a chat into Pinned', async () => {
  const chat = {
    id: 'c1',
    title: 'Чат',
    pinned: false,
    folderId: null,
    unread: false,
    working: false,
  };
  route((url, init) => {
    if (url === '/api/chats') return json([chat]);
    if (url === '/api/chats/c1' && init?.method === 'PATCH') {
      const changes = JSON.parse(String(init.body)) as { pinned: boolean };
      chat.pinned = changes.pinned;
      return json({ ...chat, pinned: chat.pinned });
    }
    if (url === '/api/chats/c1') return json({ id: 'c1', title: 'Чат', messages: [] });
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  const row = await screen.findByRole('button', { name: 'Чат' });
  const data = dragData();
  fireEvent.dragStart(row, { dataTransfer: data });
  const pinned = screen.getByRole('button', { name: 'Закреплённые' });
  fireEvent.dragOver(pinned, { dataTransfer: data });
  fireEvent.drop(pinned, { dataTransfer: data });

  await waitFor(() => expect(screen.queryByText('Недавние')).not.toBeInTheDocument());
  expect(screen.getByText('Закреплённые')).toBeInTheDocument();
  const patch = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/chats/c1' &&
      (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(JSON.parse(String((patch?.[1] as RequestInit | undefined)?.body))).toEqual({
    pinned: true,
  });
});

async function openAdmin(): Promise<void> {
  fireEvent.click(await screen.findByRole('button', { name: /Локальный профиль/ }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Пользователи и группы' }));
}

test('opens users and groups from the profile menu', async () => {
  fetchMock.mockImplementation((input: string) => {
    const url = String(input);
    if (url === '/api/chats' || url === '/api/folders') return json([]);
    if (url === '/api/users') {
      return json([
        { id: 'u1', externalId: 'anna', displayName: 'Анна Морозова', role: 'admin' },
        { id: 'u2', externalId: 'igor', displayName: 'Игорь Петров', role: 'guest' },
      ]);
    }
    if (url === '/api/groups') return json([{ id: 'g1', name: 'Дизайн', memberIds: ['u1'] }]);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await openAdmin();

  expect(await screen.findByRole('heading', { name: 'Анна Морозова' })).toBeInTheDocument();
  expect(screen.getAllByText('anna · Администратор').length).toBeGreaterThan(0);
  expect(screen.getAllByRole('button', { name: /^Дизайн/ }).length).toBeGreaterThan(0);
  expect(screen.queryByText('Недавние')).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'К чатам' }));
  expect(await screen.findByRole('heading', { name: 'Чем помочь сегодня?' })).toBeInTheDocument();
});

test('creates a group and selects it', async () => {
  const groups: { id: string; name: string; memberIds: string[] }[] = [];
  route((url, init) => {
    if (url === '/api/chats' || url === '/api/folders') return json([]);
    if (url === '/api/users') {
      return json([{ id: 'u1', externalId: 'anna', displayName: 'Анна Морозова', role: 'user' }]);
    }
    if (url === '/api/groups' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body)) as { name: string };
      const group = { id: 'g1', name: body.name, memberIds: [] };
      groups.push(group);
      return json(group, 201);
    }
    if (url === '/api/groups') return json(groups);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await openAdmin();
  fireEvent.click(await screen.findByRole('button', { name: 'Добавить группу' }));
  fireEvent.change(screen.getByRole('textbox', { name: 'Название новой группы' }), {
    target: { value: 'Дизайн' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Создать' }));

  expect(await screen.findByRole('heading', { name: 'Дизайн' })).toBeInTheDocument();
  expect(screen.getAllByText('0 участников').length).toBeGreaterThan(0);
  const post = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/groups' && (init as RequestInit | undefined)?.method === 'POST',
  );
  expect(JSON.parse(String((post?.[1] as RequestInit | undefined)?.body))).toEqual({
    name: 'Дизайн',
  });
});

test('adds and removes a group member', async () => {
  let memberIds: string[] = [];
  route((url, init) => {
    if (url === '/api/chats' || url === '/api/folders') return json([]);
    if (url === '/api/users') {
      return json([
        { id: 'u1', externalId: 'anna', displayName: 'Анна Морозова', role: 'user' },
        { id: 'u2', externalId: 'igor', displayName: 'Игорь Петров', role: 'guest' },
      ]);
    }
    if (url === '/api/groups') {
      return json([{ id: 'g1', name: 'Дизайн', memberIds: [...memberIds] }]);
    }
    if (url === '/api/groups/g1/members/u2' && init?.method === 'PUT') {
      memberIds = ['u2'];
      return json(null, 204);
    }
    if (url === '/api/groups/g1/members/u2' && init?.method === 'DELETE') {
      memberIds = [];
      return json(null, 204);
    }
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await openAdmin();
  fireEvent.click(await screen.findByRole('button', { name: /^Дизайн/ }));
  expect(await screen.findByText('В группе пока нет участников.')).toBeInTheDocument();

  const picker = screen.getByRole('combobox', { name: 'Добавить участника' });
  fireEvent.focus(picker);
  fireEvent.change(picker, { target: { value: 'Игорь' } });
  fireEvent.click(await screen.findByRole('option', { name: /Игорь Петров/ }));

  fireEvent.click(
    await screen.findByRole('button', { name: 'Удалить Игорь Петров из группы' }),
  );
  await waitFor(() =>
    expect(screen.getByText('В группе пока нет участников.')).toBeInTheDocument(),
  );

  const methods = fetchMock.mock.calls
    .filter(([url]) => String(url) === '/api/groups/g1/members/u2')
    .map(([, init]) => (init as RequestInit | undefined)?.method);
  expect(methods).toEqual(['PUT', 'DELETE']);
});

async function openSettings(): Promise<void> {
  fireEvent.click(await screen.findByRole('button', { name: /Локальный профиль/ }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Настройки' }));
}

test('opens the personal settings from the profile menu', async () => {
  route((url) => {
    if (url === '/api/chats') return json([]);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openSettings();

  expect(screen.getByRole('heading', { name: 'Анна Морозова' })).toBeInTheDocument();
  expect(screen.getAllByText('Личные настройки')).toHaveLength(2);
  expect(screen.getByRole('button', { name: /Безопасность/ })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'К чатам' })).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Новый чат' })).not.toBeInTheDocument();
  expect(panel.pathname()).toBe('/settings/personal');

  fireEvent.click(screen.getByRole('button', { name: /Безопасность/ }));
  expect(screen.getByRole('heading', { name: 'Скоро' })).toBeInTheDocument();
  expect(panel.pathname()).toBe('/settings/security');
});

test('returns from the settings to the chat they were opened from', async () => {
  route((url) => {
    if (url === '/api/chats') return json([{ id: 'c1', title: 'Дизайн-система Icarus' }]);
    if (url === '/api/chats/c1') {
      return json({
        id: 'c1',
        title: 'Дизайн-система Icarus',
        messages: [{ role: 'user', text: 'С чего начать?', ts: Date.now() }],
      });
    }
    if (url === '/api/chats/c1/read') return json({}, 204);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel('/chats/c1');

  expect(await screen.findByText('С чего начать?')).toBeInTheDocument();
  await openSettings();
  expect(await screen.findByRole('heading', { name: 'Анна Морозова' })).toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'К чатам' }));
  await waitFor(() => expect(panel.pathname()).toBe('/chats/c1'));
  expect(screen.getByText('С чего начать?')).toBeInTheDocument();
});

test('keeps the prototype settings local', async () => {
  route((url) => {
    if (url === '/api/chats') return json([]);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openSettings();

  fireEvent.change(screen.getByLabelText('Telegram username'), {
    target: { value: '@new_name' },
  });
  expect(screen.getByText('a.morozova · Администратор · @new_name')).toBeInTheDocument();

  const bot = screen.getByRole('button', { name: 'Язык ответов бота' });
  fireEvent.click(bot);
  fireEvent.click(screen.getByRole('option', { name: /English/ }));
  expect(bot).toHaveTextContent('English');

  const writes = fetchMock.mock.calls.filter(
    ([, init]) => (init as RequestInit | undefined)?.method !== undefined,
  );
  expect(writes).toEqual([]);
});

test('saves the interface language and applies it', async () => {
  const profile = { ...PROFILE };
  route(
    (url, init) => {
      if (url === '/api/profile' && init?.method === 'PATCH') {
        const body = JSON.parse(String(init.body)) as { uiLanguage: string };
        profile.uiLanguage = body.uiLanguage;
        return json(profile);
      }
      if (url === '/api/chats') return json([]);
      throw new Error(`unexpected request ${url}`);
    },
    [],
    profile,
  );
  renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openSettings();

  const ui = screen.getByRole('button', { name: 'Язык интерфейса' });
  fireEvent.click(ui);
  fireEvent.click(screen.getByRole('option', { name: /English/ }));

  const saved = await screen.findByRole('button', { name: 'Interface language' });
  expect(saved).toHaveTextContent('English');
  expect(document.documentElement.lang).toBe('en');

  const patch = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/profile' && (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(patch).toBeDefined();
  expect(JSON.parse(String((patch?.[1] as RequestInit).body))).toEqual({ uiLanguage: 'en' });
});

test('opens in the language saved in the profile', async () => {
  route(
    (url) => {
      if (url === '/api/chats') return json([]);
      throw new Error(`unexpected request ${url}`);
    },
    [],
    { ...PROFILE, uiLanguage: 'en' },
  );
  renderPanel();

  expect(
    await screen.findByRole('heading', { name: 'How can I help today?' }),
  ).toBeInTheDocument();
  expect(document.documentElement.lang).toBe('en');
});

test('uploads and removes the avatar', async () => {
  const profile = { ...PROFILE, avatarUrl: null as string | null };
  route(
    (url, init) => {
      if (url === '/api/profile/avatar' && init?.method === 'PUT') {
        profile.avatarUrl = '/api/profile/avatar?v=1';
        return json(profile);
      }
      if (url === '/api/profile/avatar' && init?.method === 'DELETE') {
        profile.avatarUrl = null;
        return json(profile);
      }
      if (url === '/api/chats') return json([]);
      throw new Error(`unexpected request ${url}`);
    },
    [],
    profile,
  );
  renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openSettings();

  const input = document.querySelector(
    '#settingsView input[type="file"]',
  ) as HTMLInputElement;
  const file = new File(['png'], 'avatar.png', { type: 'image/png' });
  Object.defineProperty(input, 'files', { configurable: true, value: [file] });
  fireEvent.change(input);

  await waitFor(() =>
    expect(document.querySelector('.admin-avatar-lg img')).toHaveAttribute(
      'src',
      '/api/profile/avatar?v=1',
    ),
  );
  expect(document.querySelector('.account .avatar img')).toHaveAttribute(
    'src',
    '/api/profile/avatar?v=1',
  );
  expect(screen.getByRole('button', { name: 'Удалить аватар' })).toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Удалить аватар' }));
  await waitFor(() => expect(document.querySelector('.admin-avatar-lg img')).toBeNull());
});

test('shows the refusal screen to a guest', async () => {
  route(() => json([]), [], { ...PROFILE, role: 'guest' });
  renderPanel();

  expect(
    await screen.findByText('Простите, вам не дали доступа, но однажды обязательно дадут.'),
  ).toBeInTheDocument();
  expect(screen.queryByPlaceholderText(PLACEHOLDER)).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /Локальный профиль/ })).not.toBeInTheDocument();
  expect(
    fetchMock.mock.calls.some(([url]) => String(url) === '/api/chats'),
  ).toBe(false);
});

test('a user reads people and groups but cannot change them', async () => {
  route(
    (url) => {
      if (url === '/api/users') {
        return json([
          { id: 'u1', externalId: 'anna', displayName: 'Анна Морозова', role: 'user' },
          { id: 'u2', externalId: 'igor', displayName: 'Игорь Петров', role: 'guest' },
        ]);
      }
      if (url === '/api/groups') {
        return json([{ id: 'g1', name: 'Дизайн', memberIds: ['u2'] }]);
      }
      throw new Error(`unexpected request ${url}`);
    },
    [],
    { ...PROFILE, role: 'user' },
  );
  renderPanel();

  await openAdmin();
  expect(await screen.findByRole('heading', { name: 'Анна Морозова' })).toBeInTheDocument();
  expect(screen.queryByRole('group', { name: 'Уровень доступа' })).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Impersonate' })).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Добавить группу' })).not.toBeInTheDocument();
  expect(
    screen.queryByRole('button', { name: /^Действия с группой/ }),
  ).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: /^Дизайн/ }));
  expect(await screen.findByRole('heading', { name: 'Дизайн' })).toBeInTheDocument();
  expect(
    screen.queryByRole('button', { name: 'Удалить Игорь Петров из группы' }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole('combobox', { name: 'Добавить участника' }),
  ).not.toBeInTheDocument();
});

test('an admin changes an access level', async () => {
  const anna = { id: 'u1', externalId: 'anna', displayName: 'Анна Морозова', role: 'guest' };
  const igor = { id: 'u2', externalId: 'igor', displayName: 'Игорь Петров', role: 'user' };
  route((url, init) => {
    if (url === '/api/users/u1' && init?.method === 'PATCH') {
      const body = JSON.parse(String(init.body)) as { role: string };
      anna.role = body.role;
      return json({ ...anna });
    }
    if (url === '/api/users') return json([anna, igor]);
    if (url === '/api/groups') return json([]);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await openAdmin();
  const level = await screen.findByRole('group', { name: 'Уровень доступа' });
  expect(within(level).getByRole('button', { name: 'Гость' })).toHaveAttribute(
    'aria-pressed',
    'true',
  );

  fireEvent.click(within(level).getByRole('button', { name: 'Пользователь' }));
  await waitFor(() =>
    expect(within(level).getByRole('button', { name: 'Пользователь' })).toHaveAttribute(
      'aria-pressed',
      'true',
    ),
  );

  const patch = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/users/u1' && (init as RequestInit | undefined)?.method === 'PATCH',
  );
  expect(JSON.parse(String((patch?.[1] as RequestInit | undefined)?.body))).toEqual({
    role: 'user',
  });
  expect(screen.getAllByText('anna · Пользователь').length).toBeGreaterThan(0);
});


test('an admin impersonates a user and comes back', async () => {
  const admin = { ...PROFILE };
  const profile = { ...admin };
  route(
    (url, init) => {
      if (url === '/api/chats' || url === '/api/folders') return json([]);
      if (url === '/api/users') {
        return json([
          { id: 'u1', externalId: 'a.morozova', displayName: 'Анна Морозова', role: 'admin' },
          { id: 'u2', externalId: 'ivan', displayName: 'Иван Петров', role: 'user' },
        ]);
      }
      if (url === '/api/groups') return json([]);
      if (url === '/api/impersonation/u2' && init?.method === 'POST') {
        Object.assign(profile, {
          id: 'u2',
          login: 'ivan',
          displayName: 'Иван Петров',
          role: 'user',
          impersonating: { id: 'u2', login: 'ivan', displayName: 'Иван Петров' },
        });
        return json(null, 204);
      }
      if (url === '/api/impersonation' && init?.method === 'DELETE') {
        Object.assign(profile, admin);
        return json(null, 204);
      }
      throw new Error(`unexpected request ${url}`);
    },
    [],
    profile,
  );
  renderPanel();

  await openAdmin();
  fireEvent.click(await screen.findByRole('button', { name: /Иван Петров/ }));
  fireEvent.click(await screen.findByRole('button', { name: 'Impersonate' }));

  expect(
    await screen.findByText("You're impersonating ivan"),
  ).toBeInTheDocument();
  expect(screen.queryByText('Пользователи и группы')).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Прекратить' }));
  await waitFor(() =>
    expect(screen.queryByText("You're impersonating ivan")).not.toBeInTheDocument(),
  );

  const methods = fetchMock.mock.calls
    .filter(([url]) => String(url).startsWith('/api/impersonation'))
    .map(([url, init]) => [String(url), (init as RequestInit | undefined)?.method]);
  expect(methods).toEqual([
    ['/api/impersonation/u2', 'POST'],
    ['/api/impersonation', 'DELETE'],
  ]);
});

test('a guest sees the impersonation banner and can stop it', async () => {
  const admin = { ...PROFILE };
  const profile = {
    ...admin,
    id: 'u3',
    login: 'newbie',
    displayName: 'Новичок',
    role: 'guest',
    impersonating: { id: 'u3', login: 'newbie', displayName: 'Новичок' },
  };
  route(
    (url, init) => {
      if (url === '/api/chats' || url === '/api/folders') return json([]);
      if (url === '/api/impersonation' && init?.method === 'DELETE') {
        Object.assign(profile, admin);
        return json(null, 204);
      }
      throw new Error(`unexpected request ${url}`);
    },
    [],
    profile,
  );
  renderPanel();

  expect(await screen.findByText("You're impersonating newbie")).toBeInTheDocument();
  expect(screen.getByText('Пока без доступа')).toBeInTheDocument();
  expect(screen.queryByRole('heading', { name: 'Чем помочь сегодня?' })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Прекратить' }));

  expect(
    await screen.findByRole('heading', { name: 'Чем помочь сегодня?' }),
  ).toBeInTheDocument();
  expect(screen.queryByText("You're impersonating newbie")).not.toBeInTheDocument();
});

async function openProviders(): Promise<void> {
  fireEvent.click(await screen.findByRole('button', { name: /Локальный профиль/ }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Возможности ИИ' }));
}

const DEEPSEEK: ProviderSummary = {
  slug: 'apideepseekcom',
  name: 'DeepSeek',
  kind: 'deepseek',
  url: 'https://api.deepseek.com',
  models: ['deepseek-flash'],
  keyHint: 'test',
  active: true,
  model: 'deepseek-flash',
};

const OPENAI: ProviderSummary = {
  slug: 'apiopenaicomv1',
  name: 'OpenAI',
  kind: 'openai',
  url: 'https://api.openai.com/v1',
  models: ['gpt-4o'],
  keyHint: '1234',
  active: false,
  model: null,
};

test('opens the providers screen with the connected provider', async () => {
  route((url) => {
    if (url === '/api/chats') return json([]);
    if (url === '/api/providers') return json([DEEPSEEK]);
    throw new Error(`unexpected request ${url}`);
  });
  const panel = renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openProviders();

  expect(await screen.findByRole('heading', { name: 'Провайдеры' })).toBeInTheDocument();
  expect(panel.pathname()).toBe('/providers');
  expect(screen.getByText('DeepSeek')).toBeInTheDocument();
  expect(screen.getByText('используется')).toBeInTheDocument();
  expect(screen.getByText('deepseek-flash · •••• test')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'К чатам' })).toBeInTheDocument();
  expect(screen.queryByText('Недавние')).not.toBeInTheDocument();
});

test('adds a provider with a key and a model', async () => {
  const providers: ProviderSummary[] = [DEEPSEEK];
  route((url, init) => {
    if (url === '/api/chats') return json([]);
    if (url === '/api/providers' && init?.method === 'POST') {
      const body = JSON.parse(String(init.body)) as {
        kind: string;
        name: string;
        url: string;
        models: string[];
      };
      providers.push({
        slug: 'apiopenaicomv1',
        name: body.name,
        kind: body.kind,
        url: body.url,
        models: body.models,
        keyHint: '1234',
        active: false,
        model: null,
      });
      return json(providers[1], 201);
    }
    if (url === '/api/providers') return json(providers);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openProviders();
  fireEvent.click(await screen.findByRole('button', { name: 'Добавить провайдера' }));

  const save = screen.getByRole('button', { name: 'Сохранить' });
  expect(save).toBeDisabled();

  fireEvent.change(screen.getByPlaceholderText('Вставьте ключ'), {
    target: { value: 'sk-openai-1234' },
  });
  expect(screen.getByText('Выберите хотя бы одну модель.')).toBeInTheDocument();

  fireEvent.click(screen.getByRole('checkbox', { name: 'gpt-4o' }));
  expect(screen.getByText('Можно сохранять.')).toBeInTheDocument();
  expect(save).toBeEnabled();

  fireEvent.click(save);

  expect(await screen.findByText('gpt-4o · •••• 1234')).toBeInTheDocument();
  expect(screen.getByText('OpenAI')).toBeInTheDocument();
  const created = fetchMock.mock.calls.find(
    ([url, init]) =>
      String(url) === '/api/providers' &&
      (init as RequestInit | undefined)?.method === 'POST',
  );
  expect(JSON.parse(String((created?.[1] as RequestInit | undefined)?.body))).toEqual({
    kind: 'openai',
    name: 'OpenAI',
    url: 'https://api.openai.com/v1',
    key: 'sk-openai-1234',
    models: ['gpt-4o'],
  });
});

test('switches the provider pi uses', async () => {
  const providers = [DEEPSEEK, OPENAI];
  route((url) => {
    if (url === '/api/chats') return json([]);
    if (url === '/api/providers/apiopenaicomv1/activate') {
      providers[0] = { ...DEEPSEEK, active: false, model: null };
      providers[1] = { ...OPENAI, active: true, model: 'gpt-4o' };
      return json(providers[1]);
    }
    if (url === '/api/providers') return json(providers);
    throw new Error(`unexpected request ${url}`);
  });
  renderPanel();

  await screen.findByRole('heading', { name: 'Чем помочь сегодня?' });
  await openProviders();

  fireEvent.click(await screen.findByRole('button', { name: 'Использовать OpenAI для чатов' }));
  await waitFor(() =>
    expect(
      screen.getByRole('button', { name: 'Использовать DeepSeek для чатов' }),
    ).toBeInTheDocument(),
  );
  expect(screen.queryByRole('button', { name: 'Использовать OpenAI для чатов' })).not.toBeInTheDocument();
});
