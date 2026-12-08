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
