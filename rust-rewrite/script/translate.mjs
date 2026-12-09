#!/usr/bin/env node
// Panel translations: English messages live in the code, the catalogs in web/src/locales.
//
//   ./script/translate          translate everything that is missing (needs DEEPSEEK_API_KEY)
//   ./script/translate --check  fail if any catalog is incomplete; no network
//
// A developer writes English and wraps it: `tr('New chat')`, or `trn('{count} member',
// '{count} members', count)` for plurals. The English text is the key; English needs no
// catalog, and every other language is a JSON file mapping those keys to translations.
// `--check` is what ./script/lint runs, so an incomplete translation fails the build.

import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.join(ROOT, 'web');
const SOURCE = path.join(WEB, 'src');
const LOCALES = path.join(SOURCE, 'locales');
const CHECK = process.argv.includes('--check');
const BATCH = 20;

const ts = loadTypeScript();

function loadTypeScript() {
  const require = createRequire(path.join(WEB, 'package.json'));
  try {
    return require('typescript');
  } catch {
    fail('typescript is not installed: run ./script/update');
  }
}

function fail(message) {
  console.error(`[x] ${message}`);
  process.exit(1);
}

/// Every `tr()`/`trn()` call in the panel source, keyed by its English text.
function collectMessages() {
  const messages = new Map();
  const problems = [];

  for (const file of sourceFiles(SOURCE)) {
    const text = fs.readFileSync(file, 'utf8');
    const source = ts.createSourceFile(
      file,
      text,
      ts.ScriptTarget.Latest,
      true,
      ts.ScriptKind.TSX,
    );
    const relative = path.relative(ROOT, file);
    const visit = (node) => {
      if (ts.isCallExpression(node) && ts.isIdentifier(node.expression)) {
        const name = node.expression.text;
        if (name === 'tr' || name === 'trn') {
          readCall(node, name, relative, source);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
  }

  function readCall(node, name, relative, source) {
    const line = source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1;
    const where = `${relative}:${line}`;
    const literal = (argument) => {
      if (
        argument !== undefined &&
        (ts.isStringLiteral(argument) || ts.isNoSubstitutionTemplateLiteral(argument))
      ) {
        return argument.text;
      }
      problems.push(`${where}: ${name}() takes string literals, not variables`);
      return null;
    };

    const one = literal(node.arguments[0]);
    if (one === null) return;
    if (name === 'tr') {
      const known = messages.get(one);
      if (known?.plural !== undefined) {
        problems.push(`${where}: "${one}" is both a message and a plural source`);
        return;
      }
      messages.set(one, { id: one });
      return;
    }

    const other = literal(node.arguments[1]);
    if (other === null) return;
    const known = messages.get(one);
    if (known !== undefined && known.plural === undefined) {
      problems.push(`${where}: "${one}" is both a message and a plural source`);
      return;
    }
    if (known?.plural !== undefined && known.plural !== other) {
      problems.push(`${where}: "${one}" already uses "${known.plural}" as its plural`);
      return;
    }
    if (!samePlaceholders(one, other)) {
      problems.push(`${where}: the singular and plural forms of "${one}" use different parameters`);
      return;
    }
    messages.set(one, { id: one, plural: other });
  }

  if (problems.length > 0) fail(problems.join('\n'));
  return messages;
}

function sourceFiles(dir) {
  const files = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...sourceFiles(full));
    } else if (/\.tsx?$/.test(entry.name) && !entry.name.includes('.test.')) {
      files.push(full);
    }
  }
  return files.sort();
}

function pluralCategories(language) {
  try {
    return new Intl.PluralRules(language).resolvedOptions().pluralCategories;
  } catch {
    fail(`"${language}" is not a language tag: rename web/src/locales/${language}.json`);
  }
}

function placeholders(text) {
  return [...new Set([...text.matchAll(/\{(\w+)\}/g)].map((match) => match[1]))].sort();
}

function samePlaceholders(first, second) {
  const left = placeholders(first);
  const right = placeholders(second);
  return left.length === right.length && left.every((name, index) => name === right[index]);
}

function sourcePlaceholders(message) {
  const names = new Set(placeholders(message.id));
  if (message.plural !== undefined) {
    for (const name of placeholders(message.plural)) names.add(name);
  }
  return [...names].sort();
}

function keepsPlaceholders(text, message) {
  const expected = sourcePlaceholders(message);
  const actual = placeholders(text);
  return (
    expected.length === actual.length && expected.every((name, index) => name === actual[index])
  );
}

/// Why a catalog value is not a complete translation; `null` when it is.
function problemWith(value, message, categories) {
  if (value === undefined) return 'is missing';
  if (message.plural === undefined) {
    if (typeof value !== 'string' || value.trim() === '') {
      return 'is not a non-empty string';
    }
    return keepsPlaceholders(value, message) ? null : `must keep ${sourcePlaceholders(message)}`;
  }

  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    return 'must be an object with plural forms';
  }
  for (const category of categories) {
    const form = value[category];
    if (typeof form !== 'string' || form.trim() === '') {
      return `has no "${category}" form`;
    }
    if (!keepsPlaceholders(form, message)) {
      return `the "${category}" form must keep ${sourcePlaceholders(message)}`;
    }
  }
  for (const key of Object.keys(value)) {
    if (!categories.includes(key)) return `has "${key}", which ${categories.join('/')} does not use`;
  }
  return null;
}

function locales() {
  if (!fs.existsSync(LOCALES)) return [];
  return fs
    .readdirSync(LOCALES)
    .filter((name) => name.endsWith('.json'))
    .sort()
    .map((name) => ({
      language: name.slice(0, -'.json'.length),
      file: path.join(LOCALES, name),
    }));
}

/// The catalogs the panel actually loads: `i18n.ts` imports each one.
function registered() {
  const text = fs.readFileSync(path.join(SOURCE, 'i18n.ts'), 'utf8');
  return new Set(
    [...text.matchAll(/from\s+['"]\.\/locales\/([\w-]+)\.json['"]/g)].map((match) => match[1]),
  );
}

function readCatalog(file) {
  try {
    const catalog = JSON.parse(fs.readFileSync(file, 'utf8'));
    if (typeof catalog !== 'object' || catalog === null || Array.isArray(catalog)) {
      fail(`${path.relative(ROOT, file)}: the catalog must be a JSON object`);
    }
    return catalog;
  } catch (error) {
    fail(`${path.relative(ROOT, file)}: ${error.message}`);
  }
}

function saveCatalog(file, catalog, categories) {
  const ordered = {};
  for (const id of Object.keys(catalog).sort()) {
    const value = catalog[id];
    if (value !== null && typeof value === 'object') {
      const forms = {};
      for (const category of categories) forms[category] = value[category];
      ordered[id] = forms;
    } else {
      ordered[id] = value;
    }
  }
  fs.writeFileSync(file, `${JSON.stringify(ordered, null, 2)}\n`);
}

function check(messages) {
  const catalogs = locales();
  if (catalogs.length === 0) fail('no translation files in web/src/locales');

  let problems = 0;
  const loaded = registered();
  for (const { language, file } of catalogs) {
    if (language === 'en') {
      console.error(`${path.relative(ROOT, file)}: English is the source language; remove the file`);
      problems += 1;
      continue;
    }
    if (!loaded.has(language)) {
      console.error(`${path.relative(ROOT, file)}: not imported in web/src/i18n.ts`);
      problems += 1;
      continue;
    }
    const categories = pluralCategories(language);
    const catalog = readCatalog(file);
    const found = [];
    for (const message of messages.values()) {
      const problem = problemWith(catalog[message.id], message, categories);
      if (problem !== null) found.push(`${message.id}: ${problem}`);
    }
    for (const id of Object.keys(catalog)) {
      if (!messages.has(id)) found.push(`${id}: no longer used in the code`);
    }
    for (const line of found) console.error(`${path.relative(ROOT, file)}: ${line}`);
    problems += found.length;
  }

  if (problems > 0) fail(`translations are incomplete (${problems} problems)`);
  const languages = catalogs.filter(({ language }) => language !== 'en').length;
  console.log(`translations are complete: ${messages.size} messages, ${languages} language(s)`);
}

async function translate(messages) {
  const catalogs = locales();
  if (catalogs.length === 0) fail('no translation files in web/src/locales');

  const baseUrl = (process.env.DEEPSEEK_BASE_URL ?? 'https://api.deepseek.com').replace(/\/+$/, '');
  const model = process.env.DEEPSEEK_MODEL ?? 'deepseek-chat';

  let failed = 0;
  const loaded = registered();
  for (const { language, file } of catalogs) {
    if (language === 'en') fail('English is the source language: remove web/src/locales/en.json');
    if (!loaded.has(language)) {
      fail(`${path.relative(ROOT, file)} is not imported in web/src/i18n.ts`);
    }
    const categories = pluralCategories(language);
    const catalog = readCatalog(file);
    let changed = false;

    for (const id of Object.keys(catalog)) {
      if (!messages.has(id)) {
        delete catalog[id];
        changed = true;
      }
    }

    const missing = [];
    for (const message of messages.values()) {
      if (problemWith(catalog[message.id], message, categories) !== null) {
        delete catalog[message.id];
        missing.push(message);
      }
    }

    if (missing.length === 0) {
      if (changed) saveCatalog(file, catalog, categories);
      console.log(`${language}: nothing to translate (${messages.size} messages)`);
      continue;
    }

    console.log(`${language}: ${missing.length} of ${messages.size} to translate`);
    const apiKey = process.env.DEEPSEEK_API_KEY;
    if (apiKey === undefined || apiKey === '') {
      fail('DEEPSEEK_API_KEY is not set: put it in .env here or in the repository root');
    }
    const name = languageName(language);
    let done = 0;
    for (let start = 0; start < missing.length; start += BATCH) {
      const batch = missing.slice(start, start + BATCH);
      const translations = await translateBatch(
        batch,
        language,
        name,
        categories,
        apiKey,
        baseUrl,
        model,
      );
      for (const [id, value] of translations) {
        catalog[id] = value;
        done += 1;
      }
      saveCatalog(file, catalog, categories);
    }
    console.log(`${language}: translated ${done}`);
    failed += missing.length - done;
  }

  if (failed > 0) fail(`${failed} message(s) were left untranslated; run ./script/translate again`);
}

function languageName(language) {
  try {
    return new Intl.DisplayNames(['en'], { type: 'language' }).of(language) ?? language;
  } catch {
    return language;
  }
}

async function translateBatch(batch, language, name, categories, apiKey, baseUrl, model) {
  const entries = batch.map((message) =>
    message.plural === undefined
      ? { english: message.id }
      : { english: message.id, plural: message.plural },
  );
  const system = [
    `You translate the interface of Icarus, a self-hosted AI chat application, from English into ${name} (${language}).`,
    'Return one JSON object and nothing else: every key is an English string from the input,',
    'and its value is the translation.',
    'Keep parameters such as {name} and {count} exactly as they are: same names, same braces.',
    `For an entry with "plural", the value is an object with exactly these forms: ${categories.join(', ')}.`,
    'Keep product names such as Icarus and Telegram as they are.',
    'Write natural, concise interface wording; do not add explanations.',
  ].join(' ');

  const answers = await ask(entries, system, apiKey, baseUrl, model);
  const translations = new Map();
  const invalid = [];

  for (const message of batch) {
    const value = answers[message.id];
    if (problemWith(value, message, categories) === null) {
      translations.set(
        message.id,
        message.plural === undefined
          ? value
          : Object.fromEntries(categories.map((category) => [category, value[category]])),
      );
    } else {
      invalid.push(message);
    }
  }

  if (invalid.length === 0) return translations;

  console.log(`${language}: ${invalid.length} answer(s) were invalid; retrying`);
  const retry = await ask(
    invalid.map((message) =>
      message.plural === undefined
        ? { english: message.id }
        : { english: message.id, plural: message.plural },
    ),
    system,
    apiKey,
    baseUrl,
    model,
  );
  const left = [];
  for (const message of invalid) {
    const value = retry[message.id];
    if (problemWith(value, message, categories) === null) {
      translations.set(
        message.id,
        message.plural === undefined
          ? value
          : Object.fromEntries(categories.map((category) => [category, value[category]])),
      );
    } else {
      left.push(`${message.id}: ${problemWith(value, message, categories)}`);
    }
  }
  if (left.length > 0) fail(`DeepSeek did not translate:\n${left.join('\n')}`);
  return translations;
}

async function ask(entries, system, apiKey, baseUrl, model) {
  const response = await fetch(`${baseUrl}/chat/completions`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${apiKey}`,
    },
    body: JSON.stringify({
      model,
      temperature: 0,
      response_format: { type: 'json_object' },
      messages: [
        { role: 'system', content: system },
        { role: 'user', content: JSON.stringify(entries, null, 2) },
      ],
    }),
    signal: AbortSignal.timeout(120_000),
  });
  if (!response.ok) {
    fail(`DeepSeek ${response.status}: ${(await response.text()).slice(0, 500)}`);
  }
  const body = await response.json();
  const content = body?.choices?.[0]?.message?.content;
  if (typeof content !== 'string') fail('DeepSeek returned no message content');
  const json = content.trim().replace(/^```(?:json)?\s*/, '').replace(/\s*```$/, '');
  try {
    const parsed = JSON.parse(json);
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
      fail('DeepSeek did not return a JSON object');
    }
    return parsed;
  } catch (error) {
    fail(`DeepSeek returned invalid JSON: ${error.message}`);
  }
}

function loadEnv(file) {
  if (!fs.existsSync(file)) return;
  for (const raw of fs.readFileSync(file, 'utf8').split('\n')) {
    let line = raw.trim();
    if (line === '' || line.startsWith('#')) continue;
    if (line.startsWith('export ')) line = line.slice('export '.length).trim();
    const equals = line.indexOf('=');
    if (equals < 1) continue;
    const key = line.slice(0, equals).trim();
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) continue;
    if (process.env[key] !== undefined) continue;
    let value = line.slice(equals + 1).trim();
    if (
      (value.startsWith('"') && value.endsWith('"')) ||
      (value.startsWith("'") && value.endsWith("'"))
    ) {
      value = value.slice(1, -1);
    }
    process.env[key] = value;
  }
}

loadEnv(path.join(ROOT, '.env'));
loadEnv(path.join(ROOT, '..', '.env'));

const messages = collectMessages();
if (CHECK) check(messages);
else await translate(messages);
