// What a turn is doing right now — the bot's own bookkeeping, collected from the pi event stream.
//
// It exists for one question: “Icarus is silent — is he thinking or dead?” The answer has to come
// from the bot itself: without waking the model, without spending a token and without touching the
// turn. That is why the state lives next to the turns and not in pi — and the model never learns
// that someone asked.

/** A provider retry in flight: pi repeats the request because the provider hiccupped. */
export type RetryState = {
  attempt: number;
  maxAttempts: number;
  /** The provider's answer, shortened: the person needs the meaning, not the whole JSON. */
  error: string;
};

export type TurnState = {
  /** When the turn started. */
  startedAt: number;
  /** When pi last said anything: this is what shows whether the turn is alive at all. */
  lastEventAt: number;
  /** The last event in human words: “calling bash”, “writing the answer”. */
  lastEvent: string;
  retry: RetryState | null;
  /** Subagents started and not finished yet. */
  subagents: number;
};

/**
 * The silence after which we say plainly that the wait is not a retry: a big tool or a subagent
 * can work for minutes, and “the model is thinking” would be a lie at that point.
 */
export const SILENCE_HINT_MS = 20_000;

/** How much of the provider's error fits into the answer. */
const ERROR_LIMIT = 140;

/** The answer when no turn is running in this conversation. */
export const QUIET = '✅ Тихо. Сейчас в этом разговоре я ничего не делаю.';

export function newTurnState(now: number): TurnState {
  return { startedAt: now, lastEventAt: now, lastEvent: 'ход начался', retry: null, subagents: 0 };
}

/** The provider hiccupped: pi repeats the request, and the person must know it isn't him. */
export function retryState(attempt: number, maxAttempts: number, errorMessage: string): RetryState {
  return { attempt, maxAttempts, error: shorten(errorMessage) };
}

/** “47 с”, “2 мин 14 с” — seconds are the unit a waiting person counts in. */
export function humanDuration(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds} с`;
  const minutes = Math.floor(seconds / 60);
  const rest = seconds % 60;
  return rest === 0 ? `${minutes} мин` : `${minutes} мин ${rest} с`;
}

/**
 * The answer to `/ping`: what the turn is doing right now.
 *
 * Lines go in the order a person needs them: how long the turn has been going, how long it has
 * been silent and with what, and — if the provider is at fault — whose fault it is.
 */
export function pingText(state: TurnState | null, now: number): string {
  if (!state) return QUIET;
  const silent = Math.max(0, now - state.lastEventAt);
  const lines = [
    `⏳ Ход идёт ${humanDuration(now - state.startedAt)}.`,
    `Последнее событие от pi: ${humanDuration(silent)} назад — ${state.lastEvent}.`,
  ];
  if (state.retry) {
    lines.push(
      `🔁 Провайдер тормозит: попытка ${state.retry.attempt} из ${state.retry.maxAttempts} — ${state.retry.error}`,
    );
  } else if (silent >= SILENCE_HINT_MS) {
    lines.push(`Тишина идёт ${humanDuration(silent)}: pi жив, просто молчит — так выглядит долгий тул или субагент.`);
  }
  if (state.subagents > 0) lines.push(`🐙 Субагентов в работе: ${state.subagents}.`);
  return lines.join('\n');
}

function shorten(message: string): string {
  const flat = message.replace(/\s+/g, ' ').trim();
  if (flat === '') return 'без подробностей';
  return flat.length > ERROR_LIMIT ? `${flat.slice(0, ERROR_LIMIT - 1)}…` : flat;
}
