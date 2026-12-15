// Task schedule: "every day at 8:00" means 8:00 by the person's clock, not UTC.
//
// The model thinks in UTC, cron on the host lives in UTC, but a person's "morning" is morning in
// their zone, and in March it arrives an hour earlier in UTC than in February. So the rule
// is stored as wall-clock time (date, hours and minutes), and the service computes the instant: it
// knows the person's time zone (env.TZ from config.yaml) and can convert wall-clock
// time into an instant so that DST doesn't shift the run by an hour.
//
// No dependencies: Intl with timeZone gives the date parts in the zone, then it's calendar
// arithmetic (days, not milliseconds), so days of 23 and 25 hours don't break the count.
import type { IcarusConfig } from '../config.ts';

/** Repetition rule: wall-clock time only; the service supplies the time zone. */
export type TaskRepeat =
  /** Once: local date and time. */
  | { kind: 'once'; date: string; time: string }
  /** Every day at the specified time. */
  | { kind: 'daily'; time: string }
  /** On the selected weekdays (0 — Sunday, like Date.getDay). */
  | { kind: 'weekly'; time: string; weekdays: number[] }
  /**
   * Cron: five fields (minute hour day-of-month month day-of-week), plus the usual macros.
   * The daily/weekly kinds stay: they are the common case and read better in the panel, and
   * old tasks must not be re-parsed. Cron is for what they can't say — "five times a day",
   * "every 15 minutes", "on the 1st and the 15th".
   */
  | { kind: 'cron'; expr: string };

export type TimeOfDay = { hour: number; minute: number };
export type CalendarDate = { year: number; month: number; day: number };

/** Cron fields as number sets: what a five-field expression expands into. */
export type CronFields = {
  minutes: number[];
  hours: number[];
  daysOfMonth: number[];
  months: number[];
  /** 0 — Sunday, like Date.getDay; "7" in an expression is read as Sunday too. */
  daysOfWeek: number[];
  /**
   * Whether the day field was written as something other than `*`. Standard cron joins the
   * two day fields with OR when both are restricted — "the 1st or Monday" — and only one of
   * them decides when the other is `*`; without these flags the rule can't be told from `*`.
   */
  dayOfMonthSet: boolean;
  dayOfWeekSet: boolean;
};

/** The usual @-macros: cron spells them out, and so do we, so that users can use them. */
const CRON_MACROS: Record<string, string> = {
  '@hourly': '0 * * * *',
  '@daily': '0 0 * * *',
  '@midnight': '0 0 * * *',
  '@weekly': '0 0 * * 0',
  '@monthly': '0 0 1 * *',
  '@yearly': '0 0 1 1 *',
  '@annually': '0 0 1 1 *',
};

const MONTH_NAMES = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];
const WEEKDAY_NAMES = ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat'];

type CronFieldKind = 'minute' | 'hour' | 'dom' | 'month' | 'dow';

const CRON_BOUNDS: Record<CronFieldKind, { min: number; max: number; names?: string[] }> = {
  minute: { min: 0, max: 59 },
  hour: { min: 0, max: 23 },
  dom: { min: 1, max: 31 },
  month: { min: 1, max: 12, names: MONTH_NAMES },
  dow: { min: 0, max: 7, names: WEEKDAY_NAMES },
};

/** A number or a name in one cron field. The names are the usual three-letter ones. */
function cronAtom(token: string, kind: CronFieldKind): number | null {
  const lower = token.trim().toLowerCase();
  if (!lower) return null;
  const names = CRON_BOUNDS[kind].names;
  if (names) {
    const index = names.indexOf(lower.slice(0, 3));
    // "march" and "mar" are the same month; a number is never a name.
    if (index >= 0 && /^[a-z]+$/.test(lower)) return kind === 'month' ? index + 1 : index;
  }
  if (!/^\d{1,2}$/.test(lower)) return null;
  return Number(lower);
}

/** One comma-separated piece: `*`, `5`, `1-5`, a step after `*` or after a range (`/2`), or `5/15`. */
function parseCronPiece(piece: string, kind: CronFieldKind): number[] | null {
  const bounds = CRON_BOUNDS[kind];
  const [rangeRaw, stepRaw, ...extra] = piece.split('/');
  if (extra.length > 0) return null;
  let step = 1;
  if (stepRaw !== undefined) {
    const clean = stepRaw.trim();
    if (!/^\d{1,2}$/.test(clean) || Number(clean) === 0) return null;
    step = Number(clean);
  }
  const source = (rangeRaw ?? '').trim();
  if (!source) return null;
  let from: number;
  let to: number;
  if (source === '*') {
    from = bounds.min;
    to = bounds.max;
  } else {
    const dash = source.split('-');
    if (dash.length > 2) return null;
    const start = cronAtom(dash[0], kind);
    if (start === null) return null;
    // `5/15` is `5,20,35,...` — the walk goes on to the end of the range, not to nothing.
    const stop = dash.length === 2 ? cronAtom(dash[1], kind) : stepRaw === undefined ? start : bounds.max;
    if (stop === null) return null;
    from = start;
    to = stop;
  }
  if (from < bounds.min || from > bounds.max || to < bounds.min || to > bounds.max || from > to) return null;
  const values: number[] = [];
  for (let value = from; value <= to; value += step) {
    // Sunday is both 0 and 7; inside the rule there is only one Sunday.
    values.push(kind === 'dow' && value === 7 ? 0 : value);
  }
  return values;
}

/** One cron field into a sorted set of numbers; garbage gives null. */
function parseCronField(field: string, kind: CronFieldKind): number[] | null {
  const values = new Set<number>();
  for (const piece of field.split(',')) {
    const parsed = parseCronPiece(piece.trim(), kind);
    if (!parsed) return null;
    for (const value of parsed) values.add(value);
  }
  return values.size > 0 ? [...values].sort((left, right) => left - right) : null;
}

/**
 * A five-field cron expression into number sets. Deliberately compatible with the usual cron:
 * `*`, lists, ranges and steps, the three-letter month and weekday names, `7` for Sunday and
 * the `@daily` macros. Seconds and the sixth field are not supported — a run is a separate
 * conversation with an agent, and "every second" would not be a schedule.
 */
export function parseCron(expr: string): CronFields | null {
  const source = expr.trim().toLowerCase().replace(/\s+/g, ' ');
  if (!source) return null;
  const fields = (CRON_MACROS[source] ?? source).split(' ');
  if (fields.length !== 5) return null;
  const minutes = parseCronField(fields[0], 'minute');
  const hours = parseCronField(fields[1], 'hour');
  const daysOfMonth = parseCronField(fields[2], 'dom');
  const months = parseCronField(fields[3], 'month');
  const daysOfWeek = parseCronField(fields[4], 'dow');
  if (!minutes || !hours || !daysOfMonth || !months || !daysOfWeek) return null;
  return {
    minutes,
    hours,
    daysOfMonth,
    months,
    daysOfWeek,
    // Like the usual cron: a field that starts with a star means "every", even with a step.
    dayOfMonthSet: !fields[2].startsWith('*'),
    dayOfWeekSet: !fields[4].startsWith('*'),
  };
}

const TIME_RE = /^([01]\d|2[0-3]):([0-5]\d)$/;
const DATE_RE = /^(\d{4})-(\d{2})-(\d{2})$/;

/** A time zone is valid if Intl accepts it: otherwise we fall back to UTC, not a TypeError. */
export function isValidTimeZone(value: unknown): value is string {
  if (typeof value !== 'string' || value.trim() === '') return false;
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: value }).format(new Date(0));
    return true;
  } catch {
    return false;
  }
}

/**
 * The person's time zone. It already lives in the config: env.TZ travels into the container so
 * dates in memory and in replies are local. The scheduler takes the same zone — otherwise
 * "remind me at 8" would fire by the container's clock, not the person's.
 */
export function taskTimeZone(config: IcarusConfig): string {
  const configured = config.env?.TZ;
  if (isValidTimeZone(configured)) return configured;
  const host = process.env.TZ;
  if (isValidTimeZone(host)) return host;
  return 'UTC';
}

export function parseTimeOfDay(value: unknown): TimeOfDay | null {
  if (typeof value !== 'string') return null;
  const match = TIME_RE.exec(value.trim());
  if (!match) return null;
  return { hour: Number(match[1]), minute: Number(match[2]) };
}

export function parseCalendarDate(value: unknown): CalendarDate | null {
  if (typeof value !== 'string') return null;
  const match = DATE_RE.exec(value.trim());
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  if (month < 1 || month > 12 || day < 1 || day > 31) return null;
  // February 31 is not a date: we check against the calendar, not a range of numbers.
  const probe = new Date(Date.UTC(year, month - 1, day));
  if (probe.getUTCMonth() !== month - 1 || probe.getUTCDate() !== day) return null;
  return { year, month, day };
}

/** Wall-clock time in the zone: what the person sees on their clock. */
export type WallClock = CalendarDate & TimeOfDay;

const formatters = new Map<string, Intl.DateTimeFormat>();

function formatterFor(timeZone: string): Intl.DateTimeFormat {
  let formatter = formatters.get(timeZone);
  if (!formatter) {
    formatter = new Intl.DateTimeFormat('en-US', {
      timeZone,
      hour12: false,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
    formatters.set(timeZone, formatter);
  }
  return formatter;
}

/** Date parts in the zone. Seconds are only needed for an honest offset. */
export function wallClockOf(date: Date, timeZone: string): WallClock & { second: number } {
  const parts = formatterFor(timeZone).formatToParts(date);
  const pick = (type: Intl.DateTimeFormatPartTypes): number =>
    Number(parts.find((part) => part.type === type)?.value ?? 0);
  // en-US with hour12:false reports midnight as "24": that's the same 00 hours, not the next day.
  return {
    year: pick('year'),
    month: pick('month'),
    day: pick('day'),
    hour: pick('hour') % 24,
    minute: pick('minute'),
    second: pick('second'),
  };
}

/** How far the zone is ahead of UTC at this instant (Dublin in summer — +1 hour). */
function zoneOffsetMs(date: Date, timeZone: string): number {
  const wall = wallClockOf(date, timeZone);
  const asUtc = Date.UTC(wall.year, wall.month - 1, wall.day, wall.hour, wall.minute, wall.second);
  return asUtc - Math.floor(date.getTime() / 1000) * 1000;
}

function wallValue(instantMs: number, timeZone: string): number {
  return instantMs + zoneOffsetMs(new Date(instantMs), timeZone);
}

/**
 * The instant for a wall-clock time. We take the zone offset at several points around
 * the target hour: on the day of a clock change the zone differs before and after the
 * transition, and the offset "at the target instant" alone misses — 01:30 happens twice in
 * autumn, while 02:30 doesn't happen at all in spring.
 *
 * Of two valid candidates we take the earlier one: the run must happen the first time, not
 * an hour after it. If there are no valid ones (a clock-change gap), we return the instant
 * right after the transition — "morning" will still come, and won't be lost.
 */
export function instantFromWall(clock: WallClock, timeZone: string): Date {
  const target = Date.UTC(clock.year, clock.month - 1, clock.day, clock.hour, clock.minute);
  const candidates = new Set<number>();
  // Clock transitions in the world range from 30 minutes to two hours; three hours in both
  // directions is enough to see the zone offset before and after the transition.
  for (let shift = -3; shift <= 3; shift += 1) {
    const probe = target + shift * 3_600_000;
    candidates.add(target - zoneOffsetMs(new Date(probe), timeZone));
  }
  const valid = [...candidates].filter((candidate) => wallValue(candidate, timeZone) === target);
  if (valid.length > 0) return new Date(Math.min(...valid));
  const fallback = target - zoneOffsetMs(new Date(target - 3_600_000), timeZone);
  return new Date(fallback);
}

/** Shift by calendar days: via Date.UTC so 23-hour DST days don't get in the way. */
function shiftDays(date: CalendarDate, days: number): CalendarDate {
  const shifted = new Date(Date.UTC(date.year, date.month - 1, date.day + days));
  return {
    year: shifted.getUTCFullYear(),
    month: shifted.getUTCMonth() + 1,
    day: shifted.getUTCDate(),
  };
}

/** Weekday in the calendar: 0 — Sunday. The time zone is irrelevant here. */
function weekdayOf(date: CalendarDate): number {
  return new Date(Date.UTC(date.year, date.month - 1, date.day)).getUTCDay();
}

/**
 * The next run strictly after `after`. `null` — there will be no more runs
 * (a one-off task is left in the past).
 */
export function nextRunAt(repeat: TaskRepeat, after: Date, timeZone: string): Date | null {
  const afterMs = after.getTime();
  if (repeat.kind === 'cron') {
    const fields = parseCron(repeat.expr ?? '');
    if (!fields) return null;
    return cronNextRun(fields, afterMs, timeZone, wallClockOf(after, timeZone));
  }
  const time = parseTimeOfDay(repeat.time);
  if (!time) return null;

  if (repeat.kind === 'once') {
    const date = parseCalendarDate(repeat.date);
    if (!date) return null;
    const instant = instantFromWall({ ...date, ...time }, timeZone);
    return instant.getTime() > afterMs ? instant : null;
  }

  const today = wallClockOf(after, timeZone);
  const days = repeat.kind === 'weekly' ? (repeat.weekdays ?? []) : null;
  // A week ahead with margin: today's run may have already passed, and the chosen
  // weekday may be just about to happen. Two weeks is enough for any set of days.
  const horizon = repeat.kind === 'weekly' ? 14 : 2;
  for (let shift = 0; shift <= horizon; shift += 1) {
    const date = shiftDays(today, shift);
    if (days && !days.includes(weekdayOf(date))) continue;
    const instant = instantFromWall({ ...date, ...time }, timeZone);
    if (instant.getTime() > afterMs) return instant;
  }
  return null;
}

/** How far ahead a cron rule may look: February 29 comes around only once in four years. */
const CRON_HORIZON_DAYS = 366 * 4 + 1;

/** Does the day fit the rule? Standard cron: of two restricted day fields, one match is enough. */
function cronDayMatches(fields: CronFields, date: CalendarDate): boolean {
  if (!fields.months.includes(date.month)) return false;
  const byMonthDay = fields.daysOfMonth.includes(date.day);
  const byWeekday = fields.daysOfWeek.includes(weekdayOf(date));
  if (fields.dayOfMonthSet && fields.dayOfWeekSet) return byMonthDay || byWeekday;
  if (fields.dayOfMonthSet) return byMonthDay;
  if (fields.dayOfWeekSet) return byWeekday;
  return true;
}

/**
 * The first cron run strictly after `after`. We walk the calendar in the person's zone — the
 * same way the daily rule works: the run happens at the hour on the wall clock, not at a
 * fixed offset from UTC. Within a day the hours and minutes are sorted, so the first match
 * that lies ahead is the next run.
 */
function cronNextRun(fields: CronFields, afterMs: number, timeZone: string, from: WallClock): Date | null {
  for (let shift = 0; shift <= CRON_HORIZON_DAYS; shift += 1) {
    const date = shiftDays(from, shift);
    if (!cronDayMatches(fields, date)) continue;
    for (const hour of fields.hours) {
      for (const minute of fields.minutes) {
        const instant = instantFromWall({ ...date, hour, minute }, timeZone);
        if (instant.getTime() > afterMs) return instant;
      }
    }
  }
  return null;
}

/** Parsing the rule from the request body: garbage must not create a "someday" task. */
export function parseRepeat(value: unknown): TaskRepeat | null {
  if (!value || typeof value !== 'object') return null;
  const raw = value as Record<string, unknown>;
  if (raw.kind === 'cron') {
    const expr = typeof raw.expr === 'string' ? raw.expr.trim().toLowerCase().replace(/\s+/g, ' ') : '';
    return expr && parseCron(expr) ? { kind: 'cron', expr } : null;
  }
  const time = parseTimeOfDay(raw.time);
  if (!time) return null;
  if (raw.kind === 'once') {
    const date = parseCalendarDate(raw.date);
    return date ? { kind: 'once', date: `${raw.date}`.trim(), time: `${raw.time}`.trim() } : null;
  }
  if (raw.kind === 'daily') return { kind: 'daily', time: `${raw.time}`.trim() };
  if (raw.kind === 'weekly') {
    const weekdays = Array.isArray(raw.weekdays)
      ? [...new Set(raw.weekdays.map(Number).filter((day) => Number.isInteger(day) && day >= 0 && day <= 6))].sort(
          (left, right) => left - right,
        )
      : [];
    if (weekdays.length === 0) return null;
    return { kind: 'weekly', time: `${raw.time}`.trim(), weekdays };
  }
  return null;
}
