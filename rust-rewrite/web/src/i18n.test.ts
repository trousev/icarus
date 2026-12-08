import { formatBytes, formatTime, setLocale, t } from './i18n';

// The language is pinned in setup.ts; here we test the mechanism itself: keys,
// parameters, plural forms and locale formats.
test('interpolates parameters', () => {
  expect(t('attach.downloadNamed', { name: 'dot.png' })).toBe('Скачать dot.png');
});

test('pluralizes by locale rules, not by exceptions', () => {
  expect(t('tool.count', { count: 1 })).toBe('1 инструмент');
  expect(t('tool.count', { count: 2 })).toBe('2 инструмента');
  expect(t('tool.count', { count: 5 })).toBe('5 инструментов');
  expect(t('tool.count', { count: 21 })).toBe('21 инструмент');
  expect(t('tool.count', { count: 111 })).toBe('111 инструментов');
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
