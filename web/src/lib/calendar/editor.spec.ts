import type { EventFieldsDto, RecurrenceDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import {
	addresses,
	draftOf,
	fieldsOf,
	newDraft,
	problem,
	recurrenceOf,
	repeatFor,
	repeatLabel,
	repeatOf,
	ruleAnchor,
	ruleChanged,
	slotStart,
	withStart,
	zones
} from './editor';

const STORED: EventFieldsDto = {
	summary: 'Planung',
	location: 'Raum 4',
	description: null,
	start: '2026-12-10T09:00:00',
	end: '2026-12-10T10:30:00',
	allDay: false,
	tzid: 'W. Europe Standard Time',
	attendees: [{ email: 'ann@example.com', name: 'Ann', partstat: 'accepted' }],
	alarms: [15],
	recurrence: null
};

describe('event editor', () => {
	it('sends a title change with the stored times untouched', () => {
		const draft = { ...draftOf(STORED), summary: 'Planning' };
		const fields = fieldsOf(draft, STORED);
		expect(fields).toEqual({
			...STORED,
			summary: 'Planning',
			attendees: [{ email: 'ann@example.com', name: 'Ann' }]
		});
	});

	it('shows an all-day event by its last day and sends the exclusive end', () => {
		const allDay = { ...STORED, allDay: true, start: '2026-12-14', end: '2026-12-16', tzid: null };
		const draft = draftOf(allDay);
		expect([draft.startDate, draft.endDate]).toEqual(['2026-12-14', '2026-12-15']);
		const fields = fieldsOf({ ...draft, endDate: '2026-12-16' }, allDay);
		expect([fields.start, fields.end, fields.tzid]).toEqual(['2026-12-14', '2026-12-17', null]);
	});

	it('starts a new event in the clicked slot, an hour long', () => {
		const at = slotStart(new Date(2026, 11, 1), 9 * 60 + 40);
		const draft = newDraft(at, false, 'Europe/Zurich');
		expect([draft.startDate, draft.startTime, draft.endTime]).toEqual([
			'2026-12-01',
			'09:30',
			'10:30'
		]);
		const fields = fieldsOf({ ...draft, summary: '  Lunch ' });
		expect(fields.summary).toBe('Lunch');
		expect([fields.start, fields.end, fields.tzid]).toEqual([
			'2026-12-01T09:30:00',
			'2026-12-01T10:30:00',
			'Europe/Zurich'
		]);
	});

	it('refuses an end before the start and bad addresses', () => {
		const draft = draftOf(STORED);
		expect(problem(draft)).toBeNull();
		expect(problem({ ...draft, endTime: '08:00' })).toMatch(/before it starts/);
		expect(problem({ ...draft, attendees: ['nobody'] })).toMatch(/not a mail address/);
	});

	it('reads typed addresses and keeps an unknown zone on offer', () => {
		expect(addresses('Ann <ann@example.com>, bo@example.com;\ncy@example.com')).toEqual([
			'ann@example.com',
			'bo@example.com',
			'cy@example.com'
		]);
		expect(zones('W. Europe Standard Time')[0]).toBe('W. Europe Standard Time');
		expect(zones(null)).toContain('UTC');
	});

	it('keeps the length when the start moves', () => {
		const moved = withStart(draftOf(STORED), '2026-12-11', '23:00');
		expect([moved.endDate, moved.endTime]).toEqual(['2026-12-12', '00:30']);
		const allDay = draftOf({ ...STORED, allDay: true, start: '2026-12-14', end: '2026-12-16' });
		const later = withStart(allDay, '2026-12-20', allDay.startTime);
		expect([later.startDate, later.endDate]).toEqual(['2026-12-20', '2026-12-21']);
	});

	it('sends stored text that only differs in white space as stored', () => {
		const padded = { ...STORED, description: 'Agenda\r\n' };
		const fields = fieldsOf({ ...draftOf(padded), description: 'Agenda' }, padded);
		expect(fields.description).toBe('Agenda\r\n');
	});

	describe('repeat', () => {
		// 2026-12-07 is a Monday.
		const MONDAY: EventFieldsDto = {
			...STORED,
			start: '2026-12-07T09:00:00',
			end: '2026-12-07T10:00:00',
			tzid: 'Europe/Zurich'
		};
		const rule = (over: Partial<RecurrenceDto>): RecurrenceDto => ({
			frequency: 'weekly',
			interval: 1,
			count: null,
			until: null,
			byDay: [],
			byMonthDay: [],
			byMonth: [],
			exdates: [],
			...over
		});
		const created = (repeat: ReturnType<typeof repeatFor>, start = MONDAY.start) =>
			fieldsOf({ ...draftOf({ ...MONDAY, start }), repeat }).recurrence;

		it('saves each preset as a plain rule and reads it back', () => {
			expect(newDraft(new Date(2026, 11, 7), false).repeat.kind).toBe('none');
			expect(created(repeatFor('none'))).toBeNull();
			for (const kind of ['daily', 'weekly', 'monthly', 'yearly'] as const) {
				const sent = created(repeatFor(kind));
				expect(sent).toEqual(rule({ frequency: kind }));
				expect(repeatOf(sent, '2026-12-07')).toEqual(repeatFor(kind));
			}
		});

		it('saves custom rules anchored to the start and reads them back', () => {
			const weekly = { ...repeatFor('custom', 'weekly'), interval: 2, weekdays: ['we' as const] };
			const sent = created(weekly);
			// The start's Monday is always included.
			expect(sent).toEqual(
				rule({
					interval: 2,
					byDay: [
						{ ordinal: null, weekday: 'mo' },
						{ ordinal: null, weekday: 'we' }
					]
				})
			);
			expect(repeatOf(sent, '2026-12-07')).toEqual({ ...weekly, weekdays: ['mo', 'we'] });

			const byDate = { ...repeatFor('custom', 'monthly'), monthly: 'date' as const };
			const onTenth = created(byDate, '2026-12-10T09:00:00');
			expect(onTenth).toEqual(rule({ frequency: 'monthly', byMonthDay: [10] }));
			expect(repeatOf(onTenth, '2026-12-10')).toEqual(byDate);

			// 2026-12-08 is the second Tuesday.
			const byWeekday = { ...repeatFor('custom', 'monthly'), monthly: 'weekday' as const };
			const secondTuesday = created(byWeekday, '2026-12-08T09:00:00');
			expect(secondTuesday).toEqual(
				rule({ frequency: 'monthly', byDay: [{ ordinal: 2, weekday: 'tu' }] })
			);
			expect(repeatOf(secondTuesday, '2026-12-08')).toEqual(byWeekday);

			const until = { ...repeatFor('custom', 'daily'), end: 'until' as const, until: '2027-01-31' };
			const untilSent = created(until);
			expect(untilSent).toEqual(rule({ frequency: 'daily', until: '2027-01-31' }));
			expect(repeatOf(untilSent, '2026-12-07')).toEqual(until);
			// A stored UTC UNTIL is read as the day in the event's zone.
			expect(
				repeatOf(rule({ until: '2027-01-31T22:59:59Z' }), '2026-12-07', false, 'Europe/Zurich')
					.until
			).toBe('2027-01-31');

			const count = { ...repeatFor('custom', 'yearly'), end: 'count' as const, count: 5 };
			const countSent = created(count);
			expect(countSent).toEqual(rule({ frequency: 'yearly', count: 5 }));
			expect(repeatOf(countSent, '2026-12-07')).toEqual(count);
			expect(repeatLabel({ ...weekly, end: 'count', count: 5 }, '2026-12-07')).toBe(
				'Every 2 weeks on Mon, Wed, 5 times'
			);
		});

		it('sends an unchanged rule verbatim', () => {
			const stored = {
				...MONDAY,
				recurrence: rule({
					byDay: [
						{ ordinal: null, weekday: 'we' },
						{ ordinal: null, weekday: 'mo' }
					],
					until: '2027-01-31T22:59:59Z',
					exdates: ['2026-12-14T08:00:00Z']
				})
			};
			const draft = { ...draftOf(stored), summary: 'Renamed' };
			expect(draft.repeat.kind).toBe('custom');
			expect(ruleChanged(draft, stored, false)).toBe(false);
			expect(fieldsOf(draft, stored).recurrence).toBe(stored.recurrence);
			const changed = { ...draft, repeat: { ...draft.repeat, interval: 3 } };
			expect(ruleChanged(changed, stored, false)).toBe(true);
			expect(fieldsOf(changed, stored).recurrence).toMatchObject({ interval: 3, exdates: [] });
		});

		it('keeps a rule it cannot show until replacing it is confirmed', () => {
			const hidden = { ...MONDAY, recurrence: rule({}) };
			const byMonth = {
				...MONDAY,
				recurrence: rule({
					frequency: 'yearly',
					byMonth: [3],
					byDay: [{ ordinal: -1, weekday: 'su' }]
				})
			};
			for (const [stored, ruleHidden] of [
				[hidden, true],
				[byMonth, false]
			] as const) {
				const draft = { ...draftOf(stored, ruleHidden), summary: 'Renamed' };
				expect(draft.repeat.kind).toBe('kept');
				expect(draft.replaceRule).toBe(false);
				expect(ruleChanged(draft, stored, ruleHidden)).toBe(false);
				expect(fieldsOf(draft, stored).recurrence).toBe(stored.recurrence);
				// What RepeatPicker sets after "Replace the existing rule?".
				const replaced = { ...draft, repeat: repeatFor('daily'), replaceRule: true };
				expect(ruleChanged(replaced, stored, ruleHidden)).toBe(true);
				expect(fieldsOf(replaced, stored).recurrence).toEqual(rule({ frequency: 'daily' }));
				expect(replaced.replaceRule).toBe(true);
			}
			expect(repeatOf(rule({ frequency: 'hourly' }), '2026-12-07').kind).toBe('kept');
		});

		it('anchors a changed rule to the master for all and to the occurrence for following', () => {
			// A Monday and Wednesday series whose master is Monday 2026-12-07, opened on
			// Wednesday 2026-12-16.
			const occurrence = {
				...MONDAY,
				start: '2026-12-16T09:00:00',
				end: '2026-12-16T10:00:00',
				recurrence: rule({
					byDay: [
						{ ordinal: null, weekday: 'mo' },
						{ ordinal: null, weekday: 'we' }
					]
				})
			};
			const shown = { start: occurrence.start, masterStart: MONDAY.start };
			const opened = draftOf(occurrence);
			const monthly = {
				...opened,
				repeat: { ...opened.repeat, unit: 'monthly' as const, monthly: 'date' as const }
			};
			const sent = (d: typeof opened, scope: 'all' | 'following' | 'this') =>
				recurrenceOf(d, occurrence, ruleAnchor(d, shown, scope))?.byMonthDay;
			expect(sent(monthly, 'all')).toEqual([7]);
			expect(sent(monthly, 'following')).toEqual([16]);
			const moved = withStart(monthly, '2026-12-17', monthly.startTime);
			expect(sent(moved, 'all')).toEqual([8]);
			// Unchanged, every scope sends the stored rule.
			for (const scope of ['all', 'following', 'this'] as const) {
				expect(recurrenceOf(opened, occurrence, ruleAnchor(opened, shown, scope))).toBe(
					occurrence.recurrence
				);
			}
		});

		it('refuses a repeat that ends before the start or never happens', () => {
			const draft = { ...draftOf(MONDAY), repeat: repeatFor('custom', 'daily') };
			expect(problem(draft)).toBeNull();
			expect(
				problem({ ...draft, repeat: { ...draft.repeat, end: 'until', until: '2026-12-06' } })
			).toMatch(/ends before/);
			expect(problem({ ...draft, repeat: { ...draft.repeat, end: 'count', count: 0 } })).toMatch(
				/at least once/
			);
		});
	});
});
