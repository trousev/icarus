// Panel localization: the messages are English strings in the code — `tr('New chat')` — and
// `locales/<language>.json` maps them to a language. English is the source, so it needs no
// file and a missing translation falls back to the English text.

import ru from './locales/ru.json';

/// Plural forms. CLDR keys (`one`, `few`, `many`, `other`) are selected by
/// `Intl.PluralRules`; each language needs every form it uses.
export type Plural = Partial<Record<Intl.LDMLPluralRule, string>>;

type Catalog = Record<string, string | Plural>;

/// `en` is the source language and stays empty: the English text is the key itself.
const LOCALES = { ru: ru as Catalog, en: {} as Catalog };

/// Every language the panel can show; the settings screen offers the same list.
export const LANGUAGES = Object.keys(LOCALES) as Array<keyof typeof LOCALES>;

export type Locale = keyof typeof LOCALES;

/// Whether a profile value names a language the panel has.
export function isLocale(value: string): value is Locale {
  return LANGUAGES.some((language) => language === value);
}

/// `?lang=` pins the language for this load and beats the saved profile.
export function hasLocaleOverride(): boolean {
  return new URLSearchParams(location.search).has('lang');
}

let locale: Locale = pickLocale();

/// Switch the language and tell the document about it: `<html lang>` and the tab title.
export function setLocale(next: Locale): void {
  locale = next;
  document.documentElement.lang = next;
  document.title = tr('Icarus — chat');
}

/// A message by its English text: `tr('Download {name}', { name })`.
export function tr(source: string, params?: Record<string, string | number>): string {
  const message = LOCALES[locale][source];
  return interpolate(typeof message === 'string' ? message : source, params);
}

/// A plural message: `trn('{count} member', '{count} members', count)`.
export function trn(
  one: string,
  other: string,
  count: number,
  params?: Record<string, string | number>,
): string {
  const message = LOCALES[locale][one];
  const template =
    typeof message === 'object'
      ? (message[new Intl.PluralRules(locale).select(count)] ?? message.other)
      : undefined;
  return interpolate(template ?? (count === 1 ? one : other), { ...params, count });
}

/// Time in the locale's format: 24-hour or 12-hour, whichever the language uses.
export function formatTime(ts: number): string {
  return new Date(ts).toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit' });
}

const BYTES: (() => string)[] = [() => tr('B'), () => tr('KB'), () => tr('MB'), () => tr('GB')];

/// File size: units come from the dictionary, the number is formatted for the locale.
export function formatBytes(bytes: number): string {
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < BYTES.length - 1) {
    value /= 1024;
    index += 1;
  }
  const number = new Intl.NumberFormat(locale, {
    maximumFractionDigits: value < 10 ? 1 : 0,
  }).format(value);
  const unit = BYTES[index];
  return `${number} ${unit === undefined ? tr('B') : unit()}`;
}

function interpolate(template: string, params?: Record<string, string | number>): string {
  if (params === undefined) return template;
  return template.replace(/\{(\w+)\}/g, (_, name: string) => String(params[name]));
}

function pickLocale(): Locale {
  const query = new URLSearchParams(location.search);
  const tag = (query.get('lang') ?? navigator.language).toLowerCase();
  const code = (Object.keys(LOCALES) as Locale[]).find((code) => tag.startsWith(code));
  return code ?? 'ru';
}

setLocale(pickLocale());
