// Матчеры jest-dom (`toBeInTheDocument` и остальные) для всех тестов панели.
import '@testing-library/jest-dom';
import { ReadableStream } from 'node:stream/web';
import { TextDecoder, TextEncoder } from 'node:util';
import { setLocale } from '../i18n';

// Panel tests assert Russian texts, so the language is pinned instead of coming from
// `navigator.language` (en-US in jsdom) and does not flip when locales are added.
setLocale('ru');

// jsdom без визуального режима: панель использует matchMedia и rAF только для удобства.
if (typeof window.matchMedia !== 'function') {
  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
}

if (typeof window.requestAnimationFrame !== 'function') {
  window.requestAnimationFrame = (callback: FrameRequestCallback) =>
    window.setTimeout(() => callback(performance.now()), 0);
}

// В jsdom нет ReadableStream/TextDecoder из Node: ими читается стрим SSE в тестах.
if (typeof globalThis.ReadableStream !== 'function') {
  globalThis.ReadableStream = ReadableStream as unknown as typeof globalThis.ReadableStream;
}
if (typeof globalThis.TextEncoder !== 'function') {
  globalThis.TextEncoder = TextEncoder as unknown as typeof globalThis.TextEncoder;
}
if (typeof globalThis.TextDecoder !== 'function') {
  globalThis.TextDecoder = TextDecoder as unknown as typeof globalThis.TextDecoder;
}

// jsdom не умеет object URL для превью вложений.
if (typeof URL.createObjectURL !== 'function') {
  URL.createObjectURL = () => 'blob:mock';
  URL.revokeObjectURL = () => undefined;
}
