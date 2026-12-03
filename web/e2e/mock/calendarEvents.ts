import type {
	CalEditDto,
	CalendarDto,
	EventDetailDto,
	EventFieldsDto,
	EventInstanceDto,
	RecurrenceDto
} from '../../../packages/api-types/src/index.ts';
import { ACCOUNT_A } from './accounts.ts';
import { ME } from './fixture.ts';

const DAY = 86_400;
const WEEK = 7 * DAY;
const utc = (y: number, m: number, d: number, h = 0, min = 0) =>
	Date.UTC(y, m - 1, d, h, min) / 1000;

export const MAX_EVENTS_SPAN = 62 * DAY;
/** The Unix seconds `time::OffsetDateTime` represents (years -9999 to 9999). */
export const MIN_TIME = -377_705_116_800;
export const MAX_TIME = 253_402_300_799;

interface MockEvent {
	calendarHref: string;
	uid: string;
	summary: string;
	start: number;
	end: number;
	allDay?: boolean;
	location?: string;
	/** Shorthand for an endless weekly `recurrence`. */
	weekly?: boolean;
	/** The rule as sent; `until` and `exdates` below narrow it further. */
	recurrence?: RecurrenceDto;
	status?: EventInstanceDto['status'];
	/** `null`: floating, its times read as UTC; default UTC. */
	tzid?: string | null;
	description?: string;
	attendees?: string[];
	alarms?: number[];
	organizer?: string;
	name?: string;
	sequence?: number;
	etag?: number;
	/** Weekly: starts left out, the last start, and overrides by RECURRENCE-ID. */
	exdates?: number[];
	until?: number;
	overrides?: Record<string, Partial<MockEvent>>;
}

/** What `calendarApi`'s configured calendars hold, as their CalDAV sync stores it. */
const INITIAL: MockEvent[] = [
	{
		calendarHref: '/dav/work/',
		uid: 'standup',
		summary: 'Standup',
		start: utc(2026, 1, 5, 8),
		end: utc(2026, 1, 5, 8, 15),
		weekly: true
	},
	{
		calendarHref: '/dav/work/',
		uid: 'review',
		summary: 'Design review',
		start: utc(2026, 11, 25, 13),
		end: utc(2026, 11, 25, 14, 30),
		location: 'Room 4'
	},
	{
		calendarHref: '/dav/personal/',
		uid: 'call',
		summary: 'Call with Sam',
		start: utc(2026, 11, 25, 13, 30),
		end: utc(2026, 11, 25, 14)
	},
	{
		calendarHref: '/dav/personal/',
		uid: 'dentist',
		summary: 'Dentist',
		start: utc(2026, 11, 25, 15),
		end: utc(2026, 11, 25, 16),
		location: 'Main St 1'
	},
	{
		calendarHref: '/dav/work/',
		uid: 'offsite',
		summary: 'Team offsite',
		start: utc(2026, 11, 26),
		end: utc(2026, 11, 28),
		allDay: true
	},
	{
		calendarHref: '/dav/personal/',
		uid: 'workshop',
		summary: 'Workshop',
		start: utc(2026, 12, 4, 9),
		end: utc(2026, 12, 4, 11),
		organizer: 'boss@example.com',
		attendees: [ME.email]
	},
	{
		calendarHref: '/dav/personal/',
		uid: 'dinner',
		summary: 'Dinner',
		start: utc(2026, 11, 27, 18, 30),
		end: utc(2026, 11, 27, 21),
		status: 'cancelled'
	},
	{
		calendarHref: '/dav/personal/',
		uid: 'night-train',
		summary: 'Night train',
		start: utc(2026, 12, 2, 20),
		end: utc(2026, 12, 3, 7)
	},
	{
		calendarHref: '/dav/work/',
		uid: 'dst-review',
		summary: 'Review after the clock change',
		start: utc(2026, 10, 25, 8),
		end: utc(2026, 10, 25, 9)
	},
	{
		calendarHref: '/dav/personal/',
		uid: 'reading',
		summary: 'Reading group',
		start: utc(2027, 3, 1, 17),
		end: utc(2027, 3, 1, 18),
		weekly: true,
		organizer: 'boss@example.com',
		attendees: [ME.email]
	},
	{
		calendarHref: '/dav/holidays/',
		uid: 'st-andrew',
		summary: "St Andrew's Day",
		start: utc(2026, 11, 30),
		end: utc(2026, 12, 1),
		allDay: true
	}
];

let EVENTS: MockEvent[] = [];
let etags = 0;

export function resetEvents(): void {
	EVENTS = INITIAL.map((e) => ({ ...e }));
}
resetEvents();

function stamp(t: number): string {
	return new Date(t * 1000).toISOString().replace(/[-:]|\.\d+/g, '');
}

function unstamp(rid: string): number {
	const m = /^(\d{4})(\d\d)(\d\d)T(\d\d)(\d\d)(\d\d)Z$/.exec(rid);
	return m ? Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]) / 1000 : NaN;
}

const WEEKDAY_ORDER = ['mo', 'tu', 'we', 'th', 'fr', 'sa', 'su'];

/** The rule of `e` as `RecurrenceDto` (without EXDATEs), or `null`. */
function ruleOf(e: MockEvent): RecurrenceDto | null {
	const rule: RecurrenceDto | null =
		e.recurrence ??
		(e.weekly
			? {
					frequency: 'weekly',
					interval: 1,
					count: null,
					until: null,
					byDay: [],
					byMonthDay: [],
					byMonth: [],
					exdates: []
				}
			: null);
	if (!rule) return null;
	return {
		...rule,
		until: e.until === undefined ? rule.until : ruleTime(e.until, e),
		exdates: []
	};
}

const recurs = (e: MockEvent) => ruleOf(e) !== null;

/** The last instant a rule's UNTIL lets an occurrence start at. */
function untilOf(until: string, e: MockEvent): number {
	if (until.length === 10) {
		return fromWall(`${until}T23:59:59`, false, e.allDay || e.tzid === undefined ? 'UTC' : e.tzid);
	}
	return Date.parse(until.endsWith('Z') ? until : `${until}Z`) / 1000;
}

/** The repeating event's starts before `to`, as the server expands them (daily, weekly). */
function slots(e: MockEvent, to: number): number[] {
	const rule = ruleOf(e);
	if (!rule) return [e.start];
	const last = Math.min(to - 1, rule.until === null ? Infinity : untilOf(rule.until, e));
	const step = rule.interval * (rule.frequency === 'daily' ? DAY : WEEK);
	// Days since the Monday of the start's week.
	const first = (new Date(`${wallText(e.start, e).slice(0, 10)}Z`).getUTCDay() + 6) % 7;
	const days =
		rule.frequency === 'weekly' && rule.byDay.length > 0
			? WEEKDAY_ORDER.flatMap((w, i) => (rule.byDay.some((d) => d.weekday === w) ? [i] : []))
			: [first];
	const out: number[] = [];
	for (let period = e.start - first * DAY; ; period += step) {
		for (const i of days) {
			const t = period + i * DAY;
			if (t < e.start) continue;
			if (t > last || (rule.count !== null && out.length >= rule.count)) {
				return out.filter((s) => !e.exdates?.includes(s));
			}
			out.push(t);
		}
	}
}

/** The occurrence `rid` of `e` as an event of its own, or `undefined`. */
function occurrenceOf(e: MockEvent, rid: string): MockEvent | undefined {
	const slot = unstamp(rid);
	if (!slots(e, slot + 1).includes(slot)) return undefined;
	const own = e.overrides?.[rid];
	return { ...e, start: slot, end: slot + e.end - e.start, ...own };
}

function instance(e: MockEvent, start: number, recurrenceId: string | null): EventInstanceDto {
	return {
		accountId: ACCOUNT_A,
		calendarHref: e.calendarHref,
		href: hrefOf(e),
		uid: e.uid,
		recurrenceId,
		start,
		end: start + e.end - e.start,
		allDay: e.allDay ?? false,
		summary: e.summary,
		location: e.location ?? null,
		status: e.status ?? null,
		partstat: null,
		floating: e.tzid === null
	};
}

const hrefOf = (e: MockEvent) => `${e.calendarHref}${e.name ?? e.uid}.ics`;

/** Offset of `zone` from UTC at Unix seconds `t`, in seconds. */
function offset(zone: string, t: number): number {
	const parts = new Intl.DateTimeFormat('en-US', {
		timeZone: zone,
		hourCycle: 'h23',
		year: 'numeric',
		month: 'numeric',
		day: 'numeric',
		hour: 'numeric',
		minute: 'numeric',
		second: 'numeric'
	}).formatToParts(new Date(t * 1000));
	const n = (type: string) => Number(parts.find((p) => p.type === type)!.value);
	return (
		Date.UTC(n('year'), n('month') - 1, n('day'), n('hour'), n('minute'), n('second')) / 1000 - t
	);
}

const iso = (t: number) => new Date(t * 1000).toISOString().slice(0, 19);

function wallText(t: number, e: Pick<MockEvent, 'allDay' | 'tzid'>): string {
	if (e.allDay) return iso(t).slice(0, 10);
	const zone = e.tzid === undefined ? 'UTC' : e.tzid;
	return iso(zone === null || zone === 'UTC' ? t : t + offset(zone, t));
}

/** UNTIL and EXDATE as `RecurrenceDto` writes them: a date, floating, or UTC with `Z`. */
function ruleTime(t: number, e: Pick<MockEvent, 'allDay' | 'tzid'>): string {
	if (e.allDay) return iso(t).slice(0, 10);
	return e.tzid === null ? iso(t) : `${iso(t)}Z`;
}

/** Unix seconds of a wall clock `text` in `zone` (`null` floating: read as UTC). */
function fromWall(text: string, allDay: boolean, zone: string | null): number {
	const wall = Date.parse(`${allDay ? `${text}T00:00:00` : text}Z`) / 1000;
	if (allDay || zone === null || zone === 'UTC') return wall;
	const guess = wall - offset(zone, wall);
	return wall - offset(zone, guess);
}

const MINE = [ME.email, 'michel@work.example'];
const organizedByMe = (e: MockEvent) => !e.organizer || MINE.includes(e.organizer);

export function eventDetail(
	accountId: number,
	href: string,
	recurrenceId: string | null = null
): EventDetailDto | undefined {
	const series = EVENTS.find((x) => accountId === ACCOUNT_A && hrefOf(x) === href);
	const e = series && recurrenceId && recurs(series) ? occurrenceOf(series, recurrenceId) : series;
	if (!e || !series) return undefined;
	const rule = ruleOf(series);
	const fields: EventFieldsDto = {
		summary: e.summary,
		location: e.location ?? null,
		description: e.description ?? null,
		start: wallText(e.start, e),
		end: wallText(e.end, e),
		allDay: e.allDay ?? false,
		tzid: e.allDay ? null : e.tzid === undefined ? 'UTC' : e.tzid,
		attendees: (e.attendees ?? []).map((email) => ({
			email,
			name: null,
			partstat: 'needs_action'
		})),
		alarms: e.alarms ?? [],
		recurrence: rule && {
			...rule,
			exdates: (series.exdates ?? []).map((t) => ruleTime(t, series))
		}
	};
	return {
		accountId,
		calendarHref: e.calendarHref,
		href,
		etag: `"${e.etag ?? 0}"`,
		uid: e.uid,
		sequence: e.sequence ?? 0,
		organizer: e.organizer ? { name: null, email: e.organizer, altEmail: null } : null,
		organizedByMe: organizedByMe(e),
		recurring: recurs(e),
		fixedAllDay:
			(e.exdates?.length ?? 0) > 0 ||
			e.until !== undefined ||
			Object.keys(e.overrides ?? {}).length > 0,
		ruleHidden: false,
		masterStart: wallText(series.start, series),
		fields
	};
}

/** What `POST /api/calendar/ops` writes once its op runs, as the server checks it. */
export type EditCheck =
	{ field: string; message: string } | { conflict: string } | { uid: string; apply: () => void };

export function checkEdit(
	calendars: readonly CalendarDto[],
	body: CalEditDto,
	me: string
): EditCheck {
	const writable = (href: string | undefined) =>
		calendars.some((c) => c.accountId === body.accountId && c.href === href && c.writable);
	if (!writable(body.calendarHref))
		return { field: 'calendarHref', message: 'no such writable calendar' };
	const existing = body.href ? EVENTS.find((e) => hrefOf(e) === body.href) : undefined;
	if (body.href && !existing) return { conflict: 'no such event' };
	if (existing && body.etag && body.etag !== `"${existing.etag ?? 0}"`) {
		return { conflict: 'the event changed since it was opened; open it again' };
	}
	const rid = existing && recurs(existing) ? body.recurrenceId : undefined;
	const scope = rid ? (body.scope ?? 'all') : 'all';
	const at = rid ? occurrenceOf(existing!, rid) : undefined;
	if (rid && !at) return { field: 'recurrenceId', message: 'no such occurrence' };
	const slot = rid ? unstamp(rid) : 0;
	const following = scope === 'following' && slot > existing!.start;
	if (body.kind === 'delete' && scope !== 'all' && (scope === 'this' || following)) {
		return {
			uid: existing!.uid,
			apply: () => {
				if (scope === 'this') existing!.exdates = [...(existing!.exdates ?? []), slot];
				else existing!.until = slot - 1;
				existing!.etag = ++etags;
			}
		};
	}
	if (body.kind === 'delete') {
		return {
			uid: existing!.uid,
			apply: () => void (EVENTS = EVENTS.filter((e) => e !== existing))
		};
	}
	if (body.kind === 'move') {
		if (!writable(body.destCalendarHref) || body.destCalendarHref === body.calendarHref) {
			return { field: 'destCalendarHref', message: 'another calendar of the account' };
		}
		return {
			uid: existing!.uid,
			apply: () => {
				existing!.calendarHref = body.destCalendarHref!;
				existing!.etag = ++etags;
			}
		};
	}
	const f = body.event;
	if (!f) return { field: 'event', message: 'a put needs the event' };
	const zone = f.allDay ? null : f.tzid;
	const start = fromWall(f.start, f.allDay, zone);
	const end = fromWall(f.end, f.allDay, zone);
	if (Number.isNaN(start)) return { field: 'start', message: 'not a date or wall clock time' };
	if (Number.isNaN(end)) return { field: 'end', message: 'not a date or wall clock time' };
	if (f.allDay ? end <= start : end < start) {
		return { field: 'end', message: 'the end must not be before the start' };
	}
	const ruleKey = (r: RecurrenceDto | null) =>
		r &&
		JSON.stringify([
			r.frequency,
			r.interval,
			r.count,
			r.until,
			r.byDay.map((d) => `${d.ordinal ?? ''}${d.weekday}`),
			r.byMonthDay,
			r.byMonth
		]);
	const ruleChanged = ruleKey(f.recurrence) !== ruleKey(existing ? ruleOf(existing) : null);
	if (rid && scope === 'this' && ruleChanged) {
		return {
			field: 'recurrence',
			message: 'one occurrence cannot repeat; change this and following or all'
		};
	}
	const guests = f.attendees.map((a) => a.email.toLowerCase()).sort();
	const held = (existing?.attendees ?? []).map((a) => a.toLowerCase()).sort();
	if (existing && !organizedByMe(existing) && guests.join() !== held.join()) {
		return { field: 'attendees', message: 'the organizer decides who is invited to this event' };
	}
	const fixed =
		(existing?.exdates?.length ?? 0) > 0 ||
		existing?.until !== undefined ||
		Object.keys(existing?.overrides ?? {}).length > 0;
	const rezoned = !f.allDay && !at?.allDay && f.tzid !== (at?.tzid === undefined ? 'UTC' : at.tzid);
	if (at && scope !== 'this' && fixed && (f.allDay !== !!at.allDay || rezoned)) {
		return {
			field: 'allDay',
			message:
				'this repeating event has exceptions or an end date; only one occurrence can switch to or from all day or another time zone'
		};
	}
	if (rid && scope === 'this') {
		return {
			uid: existing!.uid,
			apply: () => {
				existing!.overrides = {
					...existing!.overrides,
					[rid]: { summary: f.summary ?? '', location: f.location ?? undefined, start, end }
				};
				existing!.etag = ++etags;
			}
		};
	}
	if (rid && following && !organizedByMe(existing!)) {
		return {
			field: 'scope',
			message: 'only the organizer can split this series; change this occurrence or all of them'
		};
	}
	const base: MockEvent | undefined = following
		? { ...existing!, start: slot, end: slot + existing!.end - existing!.start }
		: existing;
	const unchanged = at && start === at.start && end === at.end;
	const [first, last] =
		at && base
			? unchanged
				? [base.start, base.end]
				: [base.start + start - at.start, base.end + end - at.end]
			: [start, end];
	const pick = <T>(edited: T, shown: T, kept: T) => (at && edited === shown ? kept : edited);
	const next: MockEvent = {
		...(base ?? { calendarHref: body.calendarHref, uid: `new-${++etags}` }),
		summary: pick(f.summary ?? '', at?.summary ?? '', base?.summary ?? ''),
		location: pick(f.location ?? undefined, at?.location, base?.location),
		description: pick(f.description ?? undefined, at?.description, base?.description),
		start: first,
		end: last,
		allDay: f.allDay,
		tzid: f.allDay ? undefined : f.tzid,
		attendees: f.attendees.map((a) => a.email),
		alarms: f.alarms
	};
	if (ruleChanged) {
		next.weekly = undefined;
		next.until = undefined;
		next.recurrence = f.recurrence ? { ...f.recurrence, exdates: [] } : undefined;
	}
	if (next.attendees!.length > 0 && !next.organizer) next.organizer = me;
	const seen = (e: MockEvent) =>
		JSON.stringify({ ...e, alarms: undefined, etag: undefined, sequence: undefined });
	const significant = !existing || seen(existing) !== seen(next);
	/** The exceptions of `base` from `from` on, moved with the series; the opened override as edited. */
	const rehome = (from: number) => {
		const was = base!.summary;
		const moved = first - base!.start;
		next.exdates = existing!.exdates?.filter((t) => t >= from).map((t) => t + moved);
		next.until = existing!.until === undefined || ruleChanged ? undefined : existing!.until + moved;
		next.overrides = Object.fromEntries(
			Object.entries(existing!.overrides ?? {})
				.filter(([key]) => unstamp(key) >= from)
				.map(([key, own]) => {
					const at = unstamp(key);
					const kept = own.start === at;
					const opened = key === rid ? { summary: f.summary ?? '', start, end } : {};
					return [
						stamp(at + moved),
						{
							...own,
							summary: own.summary === was ? next.summary : own.summary,
							...(kept ? { start: own.start! + moved, end: own.end! + moved } : {}),
							...opened
						}
					];
				})
		);
	};
	if (rid && following) {
		const uid = `new-${++etags}`;
		return {
			uid: existing!.uid,
			apply: () => {
				rehome(slot);
				existing!.until = slot - 1;
				existing!.exdates = existing!.exdates?.filter((t) => t < slot);
				existing!.overrides = Object.fromEntries(
					Object.entries(existing!.overrides ?? {}).filter(([key]) => unstamp(key) < slot)
				);
				existing!.etag = ++etags;
				EVENTS.push({ ...next, uid, name: uid, sequence: 0, etag: ++etags });
			}
		};
	}
	return {
		uid: next.uid,
		apply: () => {
			next.etag = ++etags;
			if (existing && recurs(existing)) rehome(-Infinity);
			next.sequence = (existing?.sequence ?? 0) + (existing && significant ? 1 : 0);
			if (existing) Object.assign(existing, next);
			else EVENTS.push(next);
		}
	};
}

/** `GET /api/calendar/events` over `calendars`: the server's overlap rule and order. */
export function eventsIn(
	calendars: readonly CalendarDto[],
	from: number,
	to: number,
	wanted: readonly { accountId: number; calendarHref: string }[]
): EventInstanceDto[] {
	const listed = (href: string) =>
		calendars.some((c) => c.href === href) &&
		(wanted.length === 0 ||
			wanted.some((w) => w.accountId === ACCOUNT_A && w.calendarHref === href));
	const out: EventInstanceDto[] = [];
	for (const e of EVENTS.filter((e) => listed(e.calendarHref))) {
		for (const slot of slots(e, to)) {
			const rid = recurs(e) ? stamp(slot) : null;
			const shown = rid ? occurrenceOf(e, rid)! : e;
			const end = shown.start + shown.end - shown.start;
			if (shown.start < to && (end > from || shown.start >= from)) {
				out.push(instance(shown, shown.start, rid));
			}
		}
	}
	const key = (i: EventInstanceDto) => [
		i.start,
		i.accountId,
		i.calendarHref,
		i.href,
		i.recurrenceId ?? ''
	];
	return out.sort((a, b) => {
		const [x, y] = [key(a), key(b)];
		const at = x.findIndex((v, n) => v !== y[n]);
		return at < 0 ? 0 : x[at] < y[at] ? -1 : 1;
	});
}
