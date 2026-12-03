import type { EventDetailDto, EventInstanceDto } from '@tagmail/api-types';
import { describe, expect, it, vi } from 'vitest';
import { involves, spans, upcomingWith, type UpcomingSource } from './activity';

const DAY = 86_400;

function instance(href: string, start: number, extra: Partial<EventInstanceDto> = {}) {
	return {
		accountId: 1,
		calendarHref: '/dav/work/',
		href,
		uid: href,
		recurrenceId: null,
		start,
		end: start + 3600,
		allDay: false,
		summary: href,
		location: null,
		status: null,
		partstat: null,
		floating: false,
		...extra
	} satisfies EventInstanceDto;
}

function detail(organizer: string | null, guests: string[]): EventDetailDto {
	return {
		accountId: 1,
		calendarHref: '/dav/work/',
		href: 'x',
		etag: null,
		uid: 'x',
		sequence: 0,
		organizer: organizer ? { name: null, email: organizer, altEmail: null } : null,
		organizedByMe: false,
		recurring: false,
		fixedAllDay: false,
		ruleHidden: false,
		masterStart: '',
		fields: {
			summary: null,
			location: null,
			description: null,
			start: '',
			end: '',
			allDay: false,
			tzid: null,
			attendees: guests.map((email) => ({ email })),
			alarms: [],
			recurrence: null
		}
	};
}

describe('upcoming events of a contact', () => {
	it('cuts the window into spans the server accepts', () => {
		expect(spans(0, 90 * DAY)).toEqual([
			[0, 60 * DAY],
			[60 * DAY, 90 * DAY]
		]);
	});

	it('matches the organizer or a guest, ignoring case', () => {
		const emails = new Set(['ana@sousa.family']);
		expect(involves(detail('Ana@Sousa.family', []), emails)).toBe(true);
		expect(involves(detail(null, ['x@y.ch', 'ANA@sousa.family']), emails)).toBe(true);
		expect(involves(detail('x@y.ch', []), emails)).toBe(false);
	});

	it('reads each series once and keeps the nearest matching instances', async () => {
		const now = 1_000 * DAY;
		const weekly = [0, 7, 14].map((d) =>
			instance('weekly.ics', now + d * DAY + 3600, { recurrenceId: `r${d}` })
		);
		const lunch = instance('lunch.ics', now + DAY);
		const gone = instance('gone.ics', now + 2 * DAY, { status: 'cancelled' });
		const other = instance('other.ics', now + 3 * DAY);
		const detailFor = vi.fn((e: EventInstanceDto) =>
			Promise.resolve(
				e.href === 'other.ics' ? detail('x@y.ch', []) : detail(null, ['ana@sousa.family'])
			)
		);
		const source: UpcomingSource = {
			// The first span also returns what the second one does, as overlapping instances would.
			events: (from) =>
				Promise.resolve(from === now ? [...weekly, lunch, gone, other] : [weekly[2]]),
			detail: detailFor
		};
		const found = await upcomingWith(
			['Ana@sousa.family'],
			now,
			source,
			new AbortController().signal,
			3
		);
		expect(found.map((e) => [e.href, e.start])).toEqual([
			['weekly.ics', now + 3600],
			['lunch.ics', now + DAY],
			['weekly.ics', now + 7 * DAY + 3600]
		]);
		expect(detailFor.mock.calls.map(([e]) => e.href).sort()).toEqual([
			'lunch.ics',
			'other.ics',
			'weekly.ics'
		]);
	});

	it('stops reading guests once the nearest events are found', async () => {
		const now = 1_000 * DAY;
		const many = Array.from({ length: 12 }, (_, i) => instance(`e${i}.ics`, now + (i + 1) * DAY));
		const detailFor = vi.fn(() => Promise.resolve(detail('ana@sousa.family', [])));
		const found = await upcomingWith(
			['ana@sousa.family'],
			now,
			{ events: (from) => Promise.resolve(from === now ? many : []), detail: detailFor },
			new AbortController().signal,
			1
		);
		expect(found.map((e) => e.href)).toEqual(['e0.ics']);
		expect(detailFor.mock.calls.length).toBeLessThanOrEqual(4);
	});

	it('gives up when the contact page closes', async () => {
		const ctl = new AbortController();
		const source: UpcomingSource = {
			events: () => Promise.resolve([instance('a.ics', 2 * DAY)]),
			detail: () => {
				ctl.abort();
				return Promise.resolve(detail(null, []));
			}
		};
		await expect(upcomingWith(['a@b.ch'], DAY, source, ctl.signal)).rejects.toThrow('aborted');
	});

	it('asks nothing for a contact without an address', async () => {
		const events = vi.fn();
		const source = { events, detail: vi.fn() } as unknown as UpcomingSource;
		expect(await upcomingWith([], 0, source, new AbortController().signal)).toEqual([]);
		expect(events).not.toHaveBeenCalled();
	});
});
