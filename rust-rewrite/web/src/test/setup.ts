// jest-dom matchers (`toBeInTheDocument` and the rest) for all panel tests.
import '@testing-library/jest-dom';
import { ReadableStream } from 'node:stream/web';
import { TextDecoder, TextEncoder } from 'node:util';
import { setLocale } from '../i18n';

// Panel tests assert Russian texts, so the language is pinned instead of coming from
// `navigator.language` (en-US in jsdom) and does not flip when locales are added.
setLocale('ru');

// jsdom without a visual mode: the panel uses matchMedia and rAF only for convenience.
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

// jsdom lacks Node's ReadableStream/TextDecoder: the tests read the SSE stream with them.
if (typeof globalThis.ReadableStream !== 'function') {
  globalThis.ReadableStream = ReadableStream as unknown as typeof globalThis.ReadableStream;
}
if (typeof globalThis.TextEncoder !== 'function') {
  globalThis.TextEncoder = TextEncoder as unknown as typeof globalThis.TextEncoder;
}
if (typeof globalThis.TextDecoder !== 'function') {
  globalThis.TextDecoder = TextDecoder as unknown as typeof globalThis.TextDecoder;
}

// jsdom does not do object URLs for attachment previews.
if (typeof URL.createObjectURL !== 'function') {
  URL.createObjectURL = () => 'blob:mock';
  URL.revokeObjectURL = () => undefined;
}
