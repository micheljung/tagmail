import type { EventDetailDto, EventInstanceDto } from '@tagmail/api-types';
import { asShown, instanceKey } from '../calendar/views';

const DAY = 86_400;
/** How far ahead a contact's events are looked for. */
export const UPCOMING_DAYS = 90;
/** The server answers at most 62 days per request. */
const MAX_SPAN = 60 * DAY;
/** Events whose guests are read, at most; each costs a request. */
const MAX_CHECKED = 30;
const PARALLEL = 4;

/** `[from, to)` cut into pieces the events route accepts. */
export function spans(from: number, to: number, max = MAX_SPAN): [number, number][] {
	const out: [number, number][] = [];
	for (let at = from; at < to; at += max) out.push([at, Math.min(at + max, to)]);
	return out;
}

/** The organizer or a guest is one of `emails` (lowercase). */
export function involves(
	detail: Pick<EventDetailDto, 'organizer' | 'fields'>,
	emails: ReadonlySet<string>
): boolean {
	const people = [detail.organizer?.email, ...detail.fields.attendees.map((a) => a.email)];
	return people.some((e) => !!e && emails.has(e.toLowerCase()));
}

const seriesKey = (e: Pick<EventInstanceDto, 'accountId' | 'href'>) => `${e.accountId}\n${e.href}`;

export interface UpcomingSource {
	events(from: number, to: number, signal: AbortSignal): Promise<EventInstanceDto[]>;
	detail(e: EventInstanceDto, signal: AbortSignal): Promise<EventDetailDto>;
}

/**
 * The next `limit` events the contact organizes or is invited to. Instances
 * carry no guests, so each series' guests are read once, nearest first.
 */
export async function upcomingWith(
	emails: readonly string[],
	now: number,
	source: UpcomingSource,
	signal: AbortSignal,
	limit = 5
): Promise<EventInstanceDto[]> {
	const wanted = new Set(emails.map((e) => e.toLowerCase()));
	if (wanted.size === 0) return [];
	const pages = await Promise.all(
		spans(now, now + UPCOMING_DAYS * DAY).map(([from, to]) => source.events(from, to, signal))
	);
	const seen = new Set<string>();
	const instances = asShown(pages.flat())
		.filter((e) => e.end > now && e.status !== 'cancelled')
		.filter((e) => {
			const key = instanceKey(e);
			if (seen.has(key)) return false;
			seen.add(key);
			return true;
		})
		.sort((a, b) => a.start - b.start);
	const series = [...new Set(instances.map(seriesKey))].slice(0, MAX_CHECKED);
	const firstOf = new Map<string, EventInstanceDto>();
	for (const e of instances) if (!firstOf.has(seriesKey(e))) firstOf.set(seriesKey(e), e);
	const match = new Set<string>();
	/**
	 * Series are read nearest first; once `limit` matching instances start
	 * before the next unread series, later series cannot change the answer.
	 */
	const settled = (at: number) => {
		const before = firstOf.get(series[at])!.start;
		let found = 0;
		for (const e of instances) {
			if (e.start >= before) break;
			if (match.has(seriesKey(e)) && ++found >= limit) return true;
		}
		return false;
	};
	let next = 0;
	const worker = async () => {
		while (next < series.length && !signal.aborted && !settled(next)) {
			const key = series[next++];
			const detail = await source.detail(firstOf.get(key)!, signal).catch(() => null);
			if (detail && involves(detail, wanted)) match.add(key);
		}
	};
	await Promise.all(Array.from({ length: PARALLEL }, worker));
	if (signal.aborted) throw new DOMException('aborted', 'AbortError');
	return instances.filter((e) => match.has(seriesKey(e))).slice(0, limit);
}
