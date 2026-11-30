// Provider retries: pi repeats a request after a transient error (overload, rate limit, 5xx),
// and the person must see that Icarus is still working, not dead in a corner.
//
// A word in the feed is too much for that, and the Telegram action (“typing…”) is invisible in
// a DM topic — the client puts it into the main view (see reply.ts). So each attempt puts an
// emoji reaction on the person's message: it shows up right in the topic, costs no line of text
// and no notification, and the growing emoji tells the person how many tries have gone by.

/**
 * Reactions by attempt, in order. Only emoji from Telegram's own set: a stranger's emoji
 * comes back as `REACTION_INVALID` and the attempt would stay invisible.
 * The row reads as one phrase: “hmm, a hiccup” → “oops, again” → “the last try, honest”.
 */
export const RETRY_REACTIONS = ['🤔', '🙈', '🙏'] as const;

/** The emoji for an attempt (1-based); attempts beyond the row reuse the last one. */
export function retryReaction(attempt: number): string {
  const index = Math.min(Math.max(Math.trunc(attempt) - 1, 0), RETRY_REACTIONS.length - 1);
  return RETRY_REACTIONS[index]!;
}

/**
 * The tries ran out: silence would read as “Icarus died”, so we say it in words.
 * This goes into the answer, not a separate message: the person reads it in one place.
 */
export const GIVE_UP_REPLY =
  '😔 Пытался, но не смог: провайдер не ответил даже после повторов. Попробуй ещё раз через минуту.';
