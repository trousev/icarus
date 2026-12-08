// Panel localization: messages live in `locales/<language>.ts`; this module picks the
// language at load, interpolates parameters, pluralizes and formats for the locale.

import { ru } from './locales/ru';

/// Plural forms. CLDR keys (`one`, `few`, `many`, `other`) are selected by
/// `Intl.PluralRules`; each language needs its own set of forms.
export type Plural = Partial<Record<Intl.LDMLPluralRule, string>>;

export type MessageKey = keyof typeof ru;

/// Complete message set of a locale: a missing or extra key fails `tsc`.
export type Messages = { [K in MessageKey]: string | Plural };

const LOCALES = { ru } satisfies Record<string, Messages>;

type Locale = keyof typeof LOCALES;

let locale: Locale = 'ru';

/// Switch the language and tell the document about it: `<html lang>` and the tab title.
export function setLocale(next: Locale): void {
  locale = next;
  document.documentElement.lang = next;
  document.title = t('app.title');
}

/// Message by key with parameter interpolation: `t('attach.downloadNamed', { name })`.
export function t(key: MessageKey, params?: Record<string, string | number>): string {
  const message = LOCALES[locale][key];
  const template = typeof message === 'string' ? message : plural(message, Number(params?.count));
  if (params === undefined) return template;
  return template.replace(/\{(\w+)\}/g, (_, name: string) => String(params[name]));
}

/// Time in the locale's format: 24-hour or 12-hour, whichever the language uses.
export function formatTime(ts: number): string {
  return new Date(ts).toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit' });
}

const BYTES = ['bytes.b', 'bytes.kb', 'bytes.mb', 'bytes.gb'] as const;

/// File size: units come from the dictionary, the number is formatted for the locale.
export function formatBytes(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < BYTES.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const number = new Intl.NumberFormat(locale, {
    maximumFractionDigits: value < 10 ? 1 : 0,
  }).format(value);
  return `${number} ${t(BYTES[unit] ?? 'bytes.b')}`;
}

function plural(forms: Plural, count: number): string {
  return forms[new Intl.PluralRules(locale).select(count)] ?? forms.other ?? '';
}

/// The language is picked at load: `?lang=en`, else the browser language, else Russian.
setLocale(pickLocale());

function pickLocale(): Locale {
  const query = new URLSearchParams(location.search);
  const tag = (query.get('lang') ?? navigator.language).toLowerCase();
  const code = (Object.keys(LOCALES) as Locale[]).find((code) => tag.startsWith(code));
  return code ?? 'ru';
}
