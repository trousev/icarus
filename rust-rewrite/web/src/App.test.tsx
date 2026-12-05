import { render, screen } from '@testing-library/react';
import App from './App';

// jsdom не приносит fetch: в тестах сеть задаём сами.
const fetchMock = jest.fn();

beforeEach(() => {
  fetchMock.mockReset();
  globalThis.fetch = fetchMock as unknown as typeof fetch;
});

test('показывает версию сервиса и состояние базы', async () => {
  fetchMock.mockResolvedValue({
    ok: true,
    json: async () => ({ ok: true, version: '0.1.0', db: true }),
  } as unknown as Response);
  render(<App />);

  expect(await screen.findByText('0.1.0')).toBeInTheDocument();
  expect(screen.getByText('на связи')).toBeInTheDocument();
});

test('показывает ошибку, если сервис недоступен', async () => {
  fetchMock.mockRejectedValue(new Error('сеть'));
  render(<App />);

  expect(await screen.findByText('Error: сеть')).toBeInTheDocument();
});
