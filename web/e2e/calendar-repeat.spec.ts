import type { Page } from '@playwright/test';
import type { CalEditDto } from '../../packages/api-types/src/index.ts';
import { expect, signIn, test } from './helpers.ts';
import { NOW } from './mock/fixture.ts';

test.use({ locale: 'en-US', timezoneId: 'Europe/Zurich' });

const HOUR_PX = 48;

async function open(page: Page, query: string) {
	// The fixtures name fixed dates; the real today must not highlight or reorder them.
	await page.clock.setFixedTime(new Date(NOW * 1000));
	await signIn(page);
	await page.request.post('/__mock/caldav', { data: { scenario: 'configured' } });
	await page.goto(`/calendar?${query}`);
}

/** What the app sent, once the mock has applied it: a reload right after shows the edit. */
async function edits(page: Page): Promise<CalEditDto[]> {
	const state = async () =>
		(await (await page.request.get('/__mock/caldav')).json()) as {
			edits: CalEditDto[];
			pendingOps: number;
		};
	await expect.poll(async () => (await state()).pendingOps).toBe(0);
	return (await state()).edits;
}

const editor = (page: Page) => page.getByRole('dialog', { name: /event/ });
const chip = (page: Page, name: string) => page.locator('[data-event]', { hasText: name });
const column = (page: Page, day: string) => page.locator(`.column[data-day="${day}"]`);

/** A new event "Gym" on Monday 2026-11-09 at 10:30, its editor open on "Custom…". */
async function newCustom(page: Page) {
	await open(page, 'view=week&date=2026-11-09');
	await column(page, '2026-11-09')
		.locator('.blank')
		.click({ position: { x: 20, y: 10 * HOUR_PX + 30 } });
	const dialog = editor(page);
	await dialog.getByLabel('Title').fill('Gym');
	await dialog.getByRole('combobox', { name: 'Repeat' }).selectOption({ label: 'Custom…' });
	await expect(dialog.getByLabel('Unit')).toHaveValue('weekly');
	return dialog;
}

test('a weekly event after 3 times shows on 3 weeks and reopens as it was saved', async ({
	page
}) => {
	const dialog = await newCustom(page);
	await dialog.getByRole('radio', { name: 'After' }).check();
	await dialog.getByLabel('Occurrences').fill('3');
	await expect(dialog.getByText('Weekly on Mon, 3 times')).toBeVisible();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[0].event?.recurrence).toMatchObject({
		frequency: 'weekly',
		interval: 1,
		count: 3,
		until: null,
		byDay: [{ ordinal: null, weekday: 'mo' }]
	});

	for (const monday of ['2026-11-09', '2026-11-16', '2026-11-23']) {
		await page.goto(`/calendar?view=week&date=${monday}`);
		await expect(column(page, monday).locator('[data-event]', { hasText: 'Gym' })).toBeVisible();
	}
	await page.goto('/calendar?view=week&date=2026-11-30');
	await expect(column(page, '2026-11-30')).toBeVisible();
	await expect(chip(page, 'Gym')).toHaveCount(0);

	await page.goto('/calendar?view=month&date=2026-11-01');
	await expect(chip(page, 'Gym')).toHaveCount(3);
	for (const monday of ['2026-11-09', '2026-11-16', '2026-11-23']) {
		await expect(
			page.locator(`.cell[data-day="${monday}"]`).locator('[data-event]', { hasText: 'Gym' })
		).toHaveCount(1);
	}

	await page.goto('/calendar?view=week&date=2026-11-16');
	await chip(page, 'Gym').click();
	await expect(dialog.getByRole('combobox', { name: 'Repeat' })).toHaveValue('custom');
	await expect(dialog.getByLabel('Unit')).toHaveValue('weekly');
	await expect(dialog.getByRole('radio', { name: 'After' })).toBeChecked();
	await expect(dialog.getByLabel('Occurrences')).toHaveValue('3');
	await expect(dialog.getByText('Weekly on Mon, 3 times')).toBeVisible();
});

test('a weekly event until a date sends it and reopens with it', async ({ page }) => {
	const dialog = await newCustom(page);
	await dialog.getByRole('radio', { name: 'On date' }).check();
	await dialog.getByLabel('Last date').fill('2026-11-30');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[0].event?.recurrence).toMatchObject({
		frequency: 'weekly',
		count: null,
		until: '2026-11-30'
	});

	await page.goto('/calendar?view=week&date=2026-11-30');
	await expect(chip(page, 'Gym')).toHaveCount(1);
	await chip(page, 'Gym').click();
	await expect(dialog.getByRole('radio', { name: 'On date' })).toBeChecked();
	await expect(dialog.getByLabel('Last date')).toHaveValue('2026-11-30');
	await page.goto('/calendar?view=week&date=2026-12-07');
	await expect(column(page, '2026-12-07')).toBeVisible();
	await expect(chip(page, 'Gym')).toHaveCount(0);
});

test('every 2 weeks on Mon and Wed keeps the start weekday', async ({ page }) => {
	const dialog = await newCustom(page);
	await dialog.getByLabel('Every').fill('2');
	const days = dialog.getByRole('group', { name: 'On days' });
	const monday = days.getByRole('button', { name: 'Monday' });
	await expect(monday).toHaveAttribute('aria-pressed', 'true');
	await expect(monday).toBeDisabled();
	await days.getByRole('button', { name: 'Wednesday' }).click();
	await expect(days.getByRole('button', { name: 'Wednesday' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await expect(dialog.getByText('Every 2 weeks on Mon, Wed')).toBeVisible();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[0].event?.recurrence).toMatchObject({
		frequency: 'weekly',
		interval: 2,
		count: null,
		until: null,
		byDay: [
			{ ordinal: null, weekday: 'mo' },
			{ ordinal: null, weekday: 'we' }
		]
	});
	await expect(chip(page, 'Gym')).toHaveCount(2);
	await expect(
		column(page, '2026-11-11').locator('[data-event]', { hasText: 'Gym' })
	).toBeVisible();
	await page.goto('/calendar?view=week&date=2026-11-16');
	await expect(column(page, '2026-11-16')).toBeVisible();
	await expect(chip(page, 'Gym')).toHaveCount(0);
	await page.goto('/calendar?view=week&date=2026-11-23');
	await expect(chip(page, 'Gym')).toHaveCount(2);
});

test('a new rule from an occurrence is for this and following only', async ({ page }) => {
	await open(page, 'view=day&date=2026-11-23');
	await chip(page, 'Standup').click();
	const dialog = editor(page);
	await expect(dialog.getByRole('combobox', { name: 'Repeat' })).toHaveValue('weekly');
	await dialog.getByRole('combobox', { name: 'Repeat' }).selectOption({ label: 'Daily' });
	await dialog.getByRole('button', { name: 'Save' }).click();
	const scope = dialog.getByRole('group', { name: 'Save changes to' });
	await expect(scope.getByRole('button', { name: 'This event', exact: true })).toBeDisabled();
	await scope.getByRole('button', { name: /This and following/ }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[0]).toMatchObject({
		kind: 'put',
		href: '/dav/work/standup.ics',
		recurrenceId: '20261123T080000Z',
		scope: 'following',
		event: {
			start: '2026-11-23T08:00:00',
			recurrence: { frequency: 'daily', interval: 1, count: null, until: null, byDay: [] }
		}
	});
	await page.goto('/calendar?view=day&date=2026-11-24');
	await expect(chip(page, 'Standup')).toBeVisible();
	await page.goto('/calendar?view=day&date=2026-11-17');
	await expect(chip(page, 'Standup')).toHaveCount(0);
	await page.goto('/calendar?view=day&date=2026-11-16');
	await expect(chip(page, 'Standup')).toBeVisible();
});
