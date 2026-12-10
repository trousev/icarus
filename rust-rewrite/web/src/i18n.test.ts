import { formatBytes, formatTime, setLocale, tr, trn } from './i18n';

// The language is pinned in setup.ts; here we test the mechanism itself: English source
// keys, parameters, plural forms and locale formats.
test('interpolates parameters', () => {
  expect(tr('Download {name}', { name: 'dot.png' })).toBe('Скачать dot.png');
});

test('pluralizes by locale rules, not by exceptions', () => {
  expect(trn('{count} tool', '{count} tools', 1)).toBe('1 инструмент');
  expect(trn('{count} tool', '{count} tools', 2)).toBe('2 инструмента');
  expect(trn('{count} tool', '{count} tools', 0)).toBe('0 инструментов');
  expect(trn('{count} tool', '{count} tools', 5)).toBe('5 инструментов');
  expect(trn('{count} tool', '{count} tools', 21)).toBe('21 инструмент');
  expect(trn('{count} tool', '{count} tools', 1.5)).toBe('1.5 инструмента');
});

test('falls back to the English source', () => {
  setLocale('en');
  expect(tr('Download {name}', { name: 'dot.png' })).toBe('Download dot.png');
  expect(trn('{count} member', '{count} members', 1)).toBe('1 member');
  expect(trn('{count} member', '{count} members', 2)).toBe('2 members');
  expect(formatBytes(1536)).toBe('1.5 KB');
  setLocale('ru');
});

test('formats size and time for the locale', () => {
  expect(formatBytes(0)).toBe('0 Б');
  expect(formatBytes(1536)).toBe('1,5 КБ');
  expect(formatTime(new Date(2026, 0, 1, 20, 19).getTime())).toBe('20:19');
});

test('tells the document about the language', () => {
  setLocale('ru');
  expect(document.documentElement.lang).toBe('ru');
  expect(document.title).toBe('Icarus — чат');
});
