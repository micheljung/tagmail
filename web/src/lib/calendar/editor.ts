import type {
	CalScopeDto,
	EventFieldsDto,
	RecurrenceDto,
	WeekdayDto,
	WeekdayNumDto
} from '@tagmail/api-types';
import { addDays, dayKey } from './views';

/** What the editor opens: a new event at a time, or a stored one (at an occurrence of a series). */
export type EditorTarget =
	| { kind: 'new'; start: Date; allDay: boolean }
	| { kind: 'edit'; accountId: number; href: string; recurrenceId: string | null };

/** What the editor form holds. All-day events show their last day, not the exclusive end. */
export interface Draft {
	summary: string;
	location: string;
	description: string;
	allDay: boolean;
	startDate: string;
	startTime: string;
	endDate: string;
	endTime: string;
	/** `null`: floating. */
	tzid: string | null;
	attendees: string[];
	alarms: number[];
	repeat: Repeat;
	/** The user confirmed replacing a rule the picker cannot show. */
	replaceRule: boolean;
}

export type RepeatUnit = 'daily' | 'weekly' | 'monthly' | 'yearly';

/**
 * How the event repeats, as the picker shows it. Presets repeat every
 * unit without an end; `custom` uses the other fields; `kept` is a stored
 * rule the picker cannot show, sent back as it is.
 */
export interface Repeat {
	kind: 'none' | RepeatUnit | 'custom' | 'kept';
	/** The unit of `custom`. */
	unit: RepeatUnit;
	interval: number;
	/** Weekly: the chosen days; the start's weekday is always added. */
	weekdays: WeekdayDto[];
	/** Monthly: on the start's day of the month, or on its Nth weekday. */
	monthly: 'date' | 'weekday';
	end: 'never' | 'until' | 'count';
	/** The inclusive last day, `YYYY-MM-DD`. */
	until: string;
	count: number;
}

export const UTC = 'UTC';
const DEFAULT_MINUTES = 60;
const SLOT_MINUTES = 30;

export const REMINDERS: readonly { minutes: number; label: string }[] = [
	{ minutes: 0, label: 'At start' },
	{ minutes: 5, label: '5 minutes before' },
	{ minutes: 10, label: '10 minutes before' },
	{ minutes: 15, label: '15 minutes before' },
	{ minutes: 30, label: '30 minutes before' },
	{ minutes: 60, label: '1 hour before' },
	{ minutes: 120, label: '2 hours before' },
	{ minutes: 1440, label: '1 day before' },
	{ minutes: 2880, label: '2 days before' },
	{ minutes: 10080, label: '1 week before' }
];

export function reminderLabel(minutes: number): string {
	return REMINDERS.find((r) => r.minutes === minutes)?.label ?? `${minutes} minutes before`;
}

const pad = (n: number) => String(n).padStart(2, '0');

function parseDay(key: string): Date {
	const [y, m, d] = key.split('-').map(Number);
	return new Date(y, m - 1, d);
}

export function browserZone(): string {
	return Intl.DateTimeFormat().resolvedOptions().timeZone || UTC;
}

/** The time zones to offer, with `current` (which may be a Windows name) kept. */
export function zones(current: string | null): string[] {
	const known =
		typeof Intl.supportedValuesOf === 'function' ? Intl.supportedValuesOf('timeZone') : [];
	const list = [UTC, ...known.filter((z) => z !== UTC)];
	return current && !list.includes(current) ? [current, ...list] : list;
}

/** A new event at `start` in the browser's zone; `allDay` for the whole day. */
export function newDraft(start: Date, allDay: boolean, tzid = browserZone()): Draft {
	const end = new Date(start.getTime() + DEFAULT_MINUTES * 60_000);
	const clock = (d: Date) => `${pad(d.getHours())}:${pad(d.getMinutes())}`;
	return {
		summary: '',
		location: '',
		description: '',
		allDay,
		startDate: dayKey(start),
		startTime: allDay ? '09:00' : clock(start),
		endDate: allDay ? dayKey(start) : dayKey(end),
		endTime: allDay ? '10:00' : clock(end),
		tzid,
		attendees: [],
		alarms: [],
		repeat: repeatFor('none'),
		replaceRule: false
	};
}

/** The slot a click `minutes` after midnight of `day` lands in. */
export function slotStart(day: Date, minutes: number): Date {
	const slot = Math.max(0, Math.floor(minutes / SLOT_MINUTES) * SLOT_MINUTES);
	return new Date(
		day.getFullYear(),
		day.getMonth(),
		day.getDate(),
		0,
		Math.min(slot, 23 * 60 + 30)
	);
}

/** `ruleHidden`: the stored rule has parts the picker cannot show. */
export function draftOf(f: EventFieldsDto, ruleHidden = false): Draft {
	const [startDate, startClock = ''] = f.start.split('T');
	const [endDate, endClock = ''] = f.end.split('T');
	return {
		summary: f.summary ?? '',
		location: f.location ?? '',
		description: f.description ?? '',
		allDay: f.allDay,
		startDate,
		startTime: f.allDay ? '09:00' : startClock.slice(0, 5),
		endDate: f.allDay ? dayKey(addDays(parseDay(endDate), -1)) : endDate,
		endTime: f.allDay ? '10:00' : endClock.slice(0, 5),
		tzid: f.allDay ? browserZone() : f.tzid,
		attendees: f.attendees.map((a) => a.email),
		alarms: [...f.alarms],
		repeat: repeatOf(f.recurrence, startDate, ruleHidden, f.tzid),
		replaceRule: false
	};
}

const wall = (date: string, time: string) => Date.parse(`${date}T${time || '00:00'}:00Z`);

/** The draft starting at `date` and `time` and lasting as long as before. */
export function withStart(d: Draft, date: string, time: string): Draft {
	const lasts = wall(d.endDate, d.endTime) - wall(d.startDate, d.startTime);
	const end = new Date(wall(date, time) + (Number.isNaN(lasts) ? 0 : lasts));
	if (!date || Number.isNaN(end.getTime())) return { ...d, startDate: date, startTime: time };
	const iso = end.toISOString();
	return {
		...d,
		startDate: date,
		startTime: time,
		endDate: iso.slice(0, 10),
		endTime: d.allDay ? d.endTime : iso.slice(11, 16)
	};
}

/** Why the draft cannot be saved; `null` when it can. */
export function problem(d: Draft): string | null {
	if (!d.startDate || !d.endDate || (!d.allDay && (!d.startTime || !d.endTime))) {
		return 'Enter a start and an end.';
	}
	const start = d.allDay ? d.startDate : `${d.startDate}T${d.startTime}`;
	const end = d.allDay ? d.endDate : `${d.endDate}T${d.endTime}`;
	if (end < start) return 'The event ends before it starts.';
	const r = d.repeat;
	if (r.kind === 'custom') {
		if (!Number.isInteger(r.interval) || r.interval < 1) return 'Repeat at least every 1.';
		if (r.end === 'until' && (!r.until || r.until < d.startDate)) {
			return 'The repeat ends before the event starts.';
		}
		if (r.end === 'count' && (!Number.isInteger(r.count) || r.count < 1)) {
			return 'Repeat at least once.';
		}
	}
	const bad = d.attendees.find((a) => !/^[^\s@<>:;,"]+@[^\s@<>:;,"]+$/.test(a));
	return bad ? `${bad} is not a mail address.` : null;
}

/**
 * The fields to send. Unchanged times keep the original's text, so an edit
 * of the title leaves them exactly as stored. A rule starts at `anchor`
 * (see `ruleAnchor`).
 */
export function fieldsOf(
	d: Draft,
	original?: EventFieldsDto,
	anchor = d.startDate
): EventFieldsDto {
	const before = original && draftOf(original);
	const same = (keys: (keyof Draft)[]) =>
		before !== undefined && keys.every((k) => before[k] === d[k]);
	const normal = (v: string | null | undefined) => (v ?? '').replace(/\r\n?/g, '\n').trim() || null;
	const text = (v: string, was?: string | null) =>
		original && normal(v) === normal(was) ? (was ?? null) : normal(v);
	const start = d.allDay ? d.startDate : `${d.startDate}T${d.startTime}:00`;
	const end = d.allDay ? dayKey(addDays(parseDay(d.endDate), 1)) : `${d.endDate}T${d.endTime}:00`;
	const times = same(['allDay', 'startDate', 'startTime', 'endDate', 'endTime', 'tzid']);
	return {
		summary: text(d.summary, original?.summary),
		location: text(d.location, original?.location),
		description: text(d.description, original?.description),
		start: times && original ? original.start : start,
		end: times && original ? original.end : end,
		allDay: d.allDay,
		tzid: d.allDay ? null : d.tzid,
		attendees: d.attendees.map((email) => ({
			email,
			name: original?.attendees.find((a) => a.email === email)?.name ?? null
		})),
		alarms: [...d.alarms],
		recurrence: recurrenceOf(d, original, anchor)
	};
}

/** Typed addresses, split at commas, semicolons and line breaks; `Name <a@b>` gives `a@b`. */
export function addresses(text: string): string[] {
	return text
		.split(/[,;\n]+/)
		.map((a) => (/<([^>]*)>/.exec(a)?.[1] ?? a).trim())
		.filter(Boolean);
}

export const WEEKDAYS: readonly WeekdayDto[] = ['mo', 'tu', 'we', 'th', 'fr', 'sa', 'su'];
const DAY_NAMES: Record<WeekdayDto, string> = {
	mo: 'Monday',
	tu: 'Tuesday',
	we: 'Wednesday',
	th: 'Thursday',
	fr: 'Friday',
	sa: 'Saturday',
	su: 'Sunday'
};
const ORDINALS = ['first', 'second', 'third', 'fourth', 'fifth'];
const UNITS: Record<RepeatUnit, string> = {
	daily: 'day',
	weekly: 'week',
	monthly: 'month',
	yearly: 'year'
};

export function weekdayOf(date: string): WeekdayDto {
	return WEEKDAYS[(parseDay(date).getDay() + 6) % 7];
}

/** Which `weekday` of its month `date` is: 1 for the first. */
export function nthOf(date: string): number {
	return Math.ceil(parseDay(date).getDate() / 7);
}

export function ordinalName(n: number): string {
	return ORDINALS[n - 1] ?? `${n}th`;
}

export function dayName(w: WeekdayDto, long = false): string {
	return long ? DAY_NAMES[w] : DAY_NAMES[w].slice(0, 3);
}

/** A fresh repeat of `kind`; `custom` repeats by `unit`. */
export function repeatFor(kind: Repeat['kind'], unit: RepeatUnit = 'weekly'): Repeat {
	return {
		kind,
		unit,
		interval: 1,
		weekdays: [],
		monthly: 'date',
		end: 'never',
		until: '',
		count: 10
	};
}

const UNIT_OF: Partial<Record<RecurrenceDto['frequency'], RepeatUnit>> = {
	daily: 'daily',
	weekly: 'weekly',
	monthly: 'monthly',
	yearly: 'yearly'
};

/** The day of a stored UNTIL: UTC is read in `tzid` when it is known. */
function untilDay(until: string, tzid: string | null): string {
	if (!until.endsWith('Z') || !tzid) return until.slice(0, 10);
	try {
		return new Intl.DateTimeFormat('en-CA', { timeZone: tzid }).format(new Date(until));
	} catch {
		return until.slice(0, 10);
	}
}

/**
 * How the picker shows `rule` of an event starting on `startDate`; `kept`
 * when it cannot (`ruleHidden`, HOURLY, BYMONTH, parts not from the start).
 */
export function repeatOf(
	rule: RecurrenceDto | null,
	startDate: string,
	ruleHidden = false,
	tzid: string | null = null
): Repeat {
	if (!rule) return repeatFor('none');
	const unit = UNIT_OF[rule.frequency];
	const kept = repeatFor('kept');
	if (
		ruleHidden ||
		!unit ||
		rule.byMonth.length > 0 ||
		(rule.count !== null && rule.until !== null) ||
		rule.interval < 1
	) {
		return kept;
	}
	const { byDay, byMonthDay } = rule;
	const plain = rule.interval === 1 && rule.count === null && rule.until === null;
	if (plain && byDay.length === 0 && byMonthDay.length === 0) return repeatFor(unit);
	const r: Repeat = {
		...repeatFor('custom', unit),
		interval: rule.interval,
		end: rule.count !== null ? 'count' : rule.until !== null ? 'until' : 'never',
		count: rule.count ?? 10,
		until: rule.until === null ? '' : untilDay(rule.until, tzid)
	};
	const start = weekdayOf(startDate);
	switch (unit) {
		case 'weekly': {
			if (byMonthDay.length > 0 || byDay.some((d) => d.ordinal !== null)) return kept;
			const days = byDay.map((d) => d.weekday);
			if (days.length > 0 && !days.includes(start)) return kept;
			return { ...r, weekdays: WEEKDAYS.filter((w) => days.includes(w)) };
		}
		case 'monthly':
			if (byDay.length === 0 && byMonthDay.length === 0) return r;
			if (byDay.length === 0 && byMonthDay.length === 1) {
				return byMonthDay[0] === parseDay(startDate).getDate() ? r : kept;
			}
			if (byMonthDay.length === 0 && byDay.length === 1) {
				const [d] = byDay;
				return d.weekday === start && d.ordinal === nthOf(startDate)
					? { ...r, monthly: 'weekday' }
					: kept;
			}
			return kept;
		default:
			return byDay.length === 0 && byMonthDay.length === 0 ? r : kept;
	}
}

/** `a` and `b` show the same rule in the picker. */
export function sameRepeat(a: Repeat, b: Repeat): boolean {
	if (a.kind !== b.kind) return false;
	if (a.kind !== 'custom') return true;
	const days = (r: Repeat) => r.weekdays.filter((w, i, all) => all.indexOf(w) === i).sort();
	return (
		a.unit === b.unit &&
		a.interval === b.interval &&
		a.end === b.end &&
		(a.end !== 'until' || a.until === b.until) &&
		(a.end !== 'count' || a.count === b.count) &&
		(a.unit !== 'weekly' || days(a).join() === days(b).join()) &&
		(a.unit !== 'monthly' || a.monthly === b.monthly)
	);
}

/** The repeat changed from `original`'s rule, or a hidden one is replaced. */
export function ruleChanged(d: Draft, original: EventFieldsDto, ruleHidden: boolean): boolean {
	const was = repeatOf(original.recurrence, original.start.slice(0, 10), ruleHidden, original.tzid);
	return d.replaceRule || !sameRepeat(d.repeat, was);
}

/** The rule `r` gives for a series starting on `anchor` (`YYYY-MM-DD`). */
function ruleOf(r: Repeat, anchor: string): RecurrenceDto | null {
	if (r.kind === 'none' || r.kind === 'kept') return null;
	const custom = r.kind === 'custom';
	const unit: RepeatUnit = r.kind === 'custom' ? r.unit : r.kind;
	const start = weekdayOf(anchor);
	const day = (weekday: WeekdayDto, ordinal: number | null = null): WeekdayNumDto => ({
		ordinal,
		weekday
	});
	let byDay: WeekdayNumDto[] = [];
	let byMonthDay: number[] = [];
	if (custom && unit === 'weekly') {
		byDay = WEEKDAYS.filter((w) => w === start || r.weekdays.includes(w)).map((w) => day(w));
	} else if (custom && unit === 'monthly') {
		if (r.monthly === 'weekday') byDay = [day(start, nthOf(anchor))];
		else byMonthDay = [parseDay(anchor).getDate()];
	}
	return {
		frequency: unit,
		interval: custom ? r.interval : 1,
		count: custom && r.end === 'count' ? r.count : null,
		until: custom && r.end === 'until' ? r.until : null,
		byDay,
		byMonthDay,
		byMonth: [],
		exdates: []
	};
}

const sameSet = <T>(a: T[], b: T[], key: (v: T) => string) =>
	a.map(key).sort().join() === b.map(key).sort().join();

/**
 * The rule to send: `original`'s verbatim when the repeat did not change
 * (always for `kept`), else the draft's, anchored to `anchor`: weekly
 * always on its weekday, monthly on its day or Nth weekday.
 */
export function recurrenceOf(
	d: Draft,
	original: EventFieldsDto | undefined,
	anchor: string
): RecurrenceDto | null {
	const before = original?.recurrence ?? null;
	if (d.repeat.kind === 'kept') return before;
	const built = ruleOf(d.repeat, anchor);
	if (!original || d.replaceRule || ruleChanged(d, original, false)) return built;
	// The same picker settings; parts taken from the anchor must match too.
	const parts = (rule: RecurrenceDto | null) => rule ?? { byDay: [], byMonthDay: [] };
	const was = parts(before);
	const now = parts(built);
	const sameDays =
		was.byDay.length === 0 ||
		sameSet(was.byDay, now.byDay, (w) => `${w.ordinal ?? ''}${w.weekday}`);
	const sameDates = was.byMonthDay.length === 0 || sameSet(was.byMonthDay, now.byMonthDay, String);
	return sameDays && sameDates ? before : built;
}

const wallOf = (text: string) => Date.parse(text.includes('T') ? `${text}Z` : `${text}T00:00:00Z`);

/**
 * The day a saved rule starts on. Scope `all` (also a master opened, where
 * `masterStart` is the shown start) keeps the master's DTSTART, moved by
 * as much as the draft moved the shown start, the way the server rebases
 * it; `following` starts at the draft; `this` keeps the shown start, so an
 * unchanged rule is sent as stored.
 */
export function ruleAnchor(
	d: Draft,
	shown?: { start: string; masterStart: string },
	scope?: CalScopeDto
): string {
	if (!shown || scope === 'following') return d.startDate;
	if (scope === 'this') return shown.start.slice(0, 10);
	const start = d.allDay ? d.startDate : `${d.startDate}T${d.startTime}`;
	const moved = wallOf(shown.masterStart) + wallOf(start) - wallOf(shown.start);
	return Number.isNaN(moved) ? d.startDate : new Date(moved).toISOString().slice(0, 10);
}

/** The repeat in words, e.g. "Every 2 weeks on Mon, Wed, 5 times". */
export function repeatLabel(r: Repeat, startDate: string): string {
	switch (r.kind) {
		case 'none':
			return 'Does not repeat';
		case 'kept':
			return 'Custom rule (kept)';
		case 'custom':
			break;
		default:
			return r.kind[0].toUpperCase() + r.kind.slice(1);
	}
	const unit = UNITS[r.unit];
	let text =
		r.interval === 1 ? r.unit[0].toUpperCase() + r.unit.slice(1) : `Every ${r.interval} ${unit}s`;
	if (r.unit === 'weekly') {
		const start = weekdayOf(startDate);
		const days = WEEKDAYS.filter((w) => w === start || r.weekdays.includes(w));
		text += ` on ${days.map((w) => dayName(w)).join(', ')}`;
	} else if (r.unit === 'monthly') {
		text +=
			r.monthly === 'weekday'
				? ` on the ${ordinalName(nthOf(startDate))} ${dayName(weekdayOf(startDate), true)}`
				: ` on day ${parseDay(startDate).getDate()}`;
	}
	if (r.end === 'count') text += r.count === 1 ? ', once' : `, ${r.count} times`;
	if (r.end === 'until') text += `, until ${r.until}`;
	return text;
}
