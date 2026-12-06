import type { Page } from '@playwright/test';
import type { CalEditDto } from '../../packages/api-types/src/index.ts';
import { expect, signIn, test } from './helpers.ts';
import { NOW } from './mock/fixture.ts';

test.use({ locale: 'en-US', timezoneId: 'Europe/Zurich' });

const HOUR_PX = 48;
const PHONE = { width: 390, height: 844 };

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

test('a click in an empty slot creates an event there with a reminder', async ({ page }) => {
	await open(page, 'view=week&date=2026-11-25');
	await page
		.locator('.column[data-day="2026-11-26"] .blank')
		.click({ position: { x: 20, y: 10 * HOUR_PX + 30 } });
	const dialog = editor(page);
	await expect(dialog.getByRole('heading', { name: 'New event' })).toBeVisible();
	await expect(dialog.getByLabel('Title')).toBeFocused();
	await page.keyboard.type('Planning');
	await expect(dialog.getByLabel('Starts')).toHaveValue('2026-11-26');
	await expect(dialog.getByLabel('at', { exact: true }).first()).toHaveValue('10:30');
	await expect(dialog.getByLabel('Time zone')).toHaveValue('Europe/Zurich');
	await dialog.getByLabel('Location').fill('Room 4');
	await dialog.getByLabel('Add reminder').selectOption({ label: '15 minutes before' });
	await expect(dialog.getByText('15 minutes before')).toBeVisible();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();

	const placed = page.locator('.column[data-day="2026-11-26"]').locator('[data-event]', {
		hasText: 'Planning'
	});
	await expect(placed).toBeVisible();
	const [sent] = await edits(page);
	expect(sent).toMatchObject({
		kind: 'put',
		accountId: 1,
		calendarHref: '/dav/personal/',
		event: {
			summary: 'Planning',
			location: 'Room 4',
			start: '2026-11-26T10:30:00',
			end: '2026-11-26T11:30:00',
			allDay: false,
			tzid: 'Europe/Zurich',
			alarms: [15]
		}
	});
	expect(sent.href).toBeUndefined();
});

test('an all-day event and one in another time zone land where they belong', async ({ page }) => {
	await open(page, 'view=week&date=2026-11-25');
	await page.locator('.all-days [data-day="2026-11-28"] .blank').click();
	const dialog = editor(page);
	await expect(dialog.getByLabel('All day')).toBeChecked();
	await dialog.getByLabel('Title').fill('Holiday');
	await dialog.getByLabel('Ends').fill('2026-11-29');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	const allDay = page.getByRole('group', { name: 'All day' });
	await expect(allDay.locator('[data-day="2026-11-29"]').getByText('Holiday')).toBeVisible();
	expect((await edits(page))[0].event).toMatchObject({
		start: '2026-11-28',
		end: '2026-11-30',
		allDay: true,
		tzid: null
	});

	await page.getByRole('button', { name: 'New event' }).click();
	await dialog.getByLabel('Title').fill('Call New York');
	await dialog.getByLabel('Starts').fill('2026-11-24');
	await dialog.getByLabel('at', { exact: true }).first().fill('09:00');
	await dialog.getByLabel('Ends').fill('2026-11-24');
	await dialog.getByLabel('at', { exact: true }).last().fill('10:00');
	await dialog.getByLabel('Time zone').selectOption('America/New_York');
	await dialog.getByRole('button', { name: 'Save' }).click();
	const call = page.locator('.column[data-day="2026-11-24"]').getByText('Call New York');
	await expect(call).toBeVisible();
	await expect(chip(page, 'Call New York').locator('.at')).toHaveText('3:00 PM');
});

test('editing changes only what was changed, and delete asks first', async ({ page }) => {
	await open(page, 'view=day&date=2026-11-25');
	await chip(page, 'Design review').click();
	const dialog = editor(page);
	await expect(dialog.getByRole('heading', { name: 'Edit event' })).toBeVisible();
	await expect(dialog.getByLabel('Title')).toHaveValue('Design review');
	await expect(dialog.getByLabel('at', { exact: true }).first()).toHaveValue('13:00');
	await expect(dialog.getByLabel('Time zone')).toHaveValue('UTC');
	await dialog.getByLabel('Title').fill('Design sign-off');
	await dialog.getByLabel('Add guest').fill('ann@example.com');
	await dialog.getByLabel('Add guest').press('Enter');
	await expect(dialog.getByText('ann@example.com')).toBeVisible();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(chip(page, 'Design sign-off')).toBeVisible();
	const [edit] = await edits(page);
	expect(edit).toMatchObject({
		kind: 'put',
		href: '/dav/work/review.ics',
		etag: '"0"',
		event: {
			summary: 'Design sign-off',
			start: '2026-11-25T13:00:00',
			end: '2026-11-25T14:30:00',
			tzid: 'UTC',
			attendees: [{ email: 'ann@example.com', name: null }]
		}
	});

	await chip(page, 'Design sign-off').click();
	await dialog.getByRole('button', { name: 'Delete', exact: true }).click();
	await dialog.getByRole('button', { name: 'Delete event' }).click();
	await expect(dialog).toBeHidden();
	await expect(chip(page, 'Design sign-off')).toHaveCount(0);
	expect((await edits(page))[1]).toMatchObject({ kind: 'delete', href: '/dav/work/review.ics' });
});

test('moving an event to another calendar and refusing a bad end', async ({ page }) => {
	await open(page, 'view=agenda&date=2026-11-25');
	await page.locator('.item[data-event="dentist"]').click();
	const dialog = editor(page);
	await dialog.getByLabel('Calendar').selectOption({ label: 'Work' });
	await dialog.getByLabel('at', { exact: true }).last().fill('14:00');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog.getByRole('alert')).toHaveText('The event ends before it starts.');
	await dialog.getByLabel('at', { exact: true }).last().fill('16:00');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	await expect(page.locator('.item[data-event="dentist"] .cal')).toHaveText('Work');
	expect(await edits(page)).toMatchObject([
		{ kind: 'move', href: '/dav/personal/dentist.ics', destCalendarHref: '/dav/work/' }
	]);
});

test('the keyboard opens, edits and closes the editor', async ({ page }) => {
	await open(page, 'view=agenda&date=2026-11-25');
	await page.locator('.item[data-event="call"]').focus();
	await page.keyboard.press('Enter');
	const dialog = editor(page);
	await expect(dialog.getByLabel('Title')).toHaveValue('Call with Sam');
	await page.keyboard.press('Escape');
	await expect(dialog).toHaveCount(0);
	await expect(async () => {
		await page.locator('.item[data-event="call"]').press('Enter');
		await expect(dialog.getByLabel('Title')).toHaveValue('Call with Sam', { timeout: 1000 });
	}).toPass();
	await dialog.getByLabel('Title').fill('Call with Sam and Kim');
	await dialog.getByLabel('Title').press('Enter');
	await expect(dialog).toBeHidden();
	await expect(page.locator('.item[data-event="call"] strong')).toHaveText('Call with Sam and Kim');
});

test('on a phone the editor fills the screen', async ({ page }) => {
	await page.setViewportSize(PHONE);
	await open(page, 'view=agenda&date=2026-11-25');
	await page.getByRole('button', { name: 'New event' }).click();
	const box = (await editor(page).boundingBox())!;
	expect([box.x, box.y, Math.round(box.width), Math.round(box.height)]).toEqual([
		0,
		0,
		PHONE.width,
		PHONE.height
	]);
	const save = await editor(page).getByRole('button', { name: 'Save' }).boundingBox();
	expect(save!.height).toBeGreaterThanOrEqual(44);
	expect(save!.y + save!.height).toBeLessThanOrEqual(PHONE.height);
});

test('an invited event keeps its guests and can be declined as it goes', async ({ page }) => {
	await open(page, 'view=agenda&date=2026-11-25');
	await page.locator('.item[data-event="workshop"]').click();
	const dialog = editor(page);
	await expect(dialog.getByText('boss@example.com organizes this event')).toBeVisible();
	await expect(dialog.getByLabel('Add guest')).toHaveCount(0);
	await dialog.getByRole('button', { name: 'Delete', exact: true }).click();
	await expect(dialog.getByRole('button', { name: 'Delete only' })).toBeVisible();
	await dialog.getByRole('button', { name: 'Delete and send decline' }).click();
	await expect(dialog).toBeHidden();
	await expect(page.locator('.item[data-event="workshop"]')).toHaveCount(0);
	expect(await edits(page)).toMatchObject([
		{ kind: 'delete', href: '/dav/personal/workshop.ics', sendDecline: true }
	]);
});

test('moving the start keeps the length', async ({ page }) => {
	await open(page, 'view=day&date=2026-11-25');
	await chip(page, 'Design review').click();
	const dialog = editor(page);
	await dialog.getByLabel('at', { exact: true }).first().fill('16:00');
	await expect(dialog.getByLabel('at', { exact: true }).last()).toHaveValue('17:30');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[0].event).toMatchObject({
		start: '2026-11-25T16:00:00',
		end: '2026-11-25T17:30:00'
	});
});

test('an occurrence of a repeating event asks which ones a change is for', async ({ page }) => {
	await open(page, 'view=day&date=2026-11-23');
	await chip(page, 'Standup').click();
	const dialog = editor(page);
	await expect(dialog.getByLabel('Title')).toHaveValue('Standup');
	await expect(dialog.getByText('changes apply to every occurrence')).toHaveCount(0);
	await dialog.getByLabel('Title').fill('Standup with Kim');
	await dialog.getByRole('button', { name: 'Save' }).click();
	const scope = dialog.getByRole('group', { name: 'Save changes to' });
	await expect(scope.getByRole('button', { name: 'This event' })).toBeFocused();
	await scope.getByRole('button', { name: 'This event' }).click();
	await expect(dialog).toBeHidden();
	await expect(chip(page, 'Standup with Kim')).toBeVisible();
	expect((await edits(page))[0]).toMatchObject({
		kind: 'put',
		href: '/dav/work/standup.ics',
		recurrenceId: '20261123T080000Z',
		scope: 'this',
		event: { summary: 'Standup with Kim', start: '2026-11-23T08:00:00' }
	});

	await page.goto('/calendar?view=day&date=2026-11-30');
	await expect(chip(page, 'Standup')).toHaveText(/Standup(?! with)/);
	await chip(page, 'Standup').click();
	await dialog.getByLabel('at', { exact: true }).first().fill('09:00');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await dialog.getByRole('button', { name: 'This and following' }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[1]).toMatchObject({
		recurrenceId: '20261130T080000Z',
		scope: 'following',
		event: { start: '2026-11-30T09:00:00', end: '2026-11-30T09:15:00' }
	});
	await page.goto('/calendar?view=day&date=2026-12-07');
	await expect(chip(page, 'Standup').locator('.at')).toHaveText('10:00 AM');
	await page.goto('/calendar?view=day&date=2026-11-16');
	await expect(chip(page, 'Standup').locator('.at')).toHaveText('9:00 AM');
});

test('on a phone the keyboard deletes an occurrence and the ones after it', async ({ page }) => {
	await page.setViewportSize(PHONE);
	await open(page, 'view=day&date=2026-11-30');
	await chip(page, 'Standup').click();
	const dialog = editor(page);
	await dialog.getByRole('button', { name: 'Delete', exact: true }).click();
	const scope = dialog.getByRole('group', { name: 'Delete' });
	await expect(scope.getByRole('button', { name: 'This event' })).toBeFocused();
	const following = (await scope
		.getByRole('button', { name: 'This and following' })
		.boundingBox())!;
	expect(following.height).toBeGreaterThanOrEqual(44);
	expect(following.y + following.height).toBeLessThanOrEqual(PHONE.height);
	await page.keyboard.press('Tab');
	await page.keyboard.press('Enter');
	await expect(dialog).toBeHidden();
	await expect(chip(page, 'Standup')).toHaveCount(0);
	expect((await edits(page))[0]).toMatchObject({
		kind: 'delete',
		recurrenceId: '20261130T080000Z',
		scope: 'following'
	});
	await page.goto('/calendar?view=day&date=2026-11-23');
	await expect(chip(page, 'Standup')).toBeVisible();
});

test('a change to all occurrences moves the series, and all day is for one', async ({ page }) => {
	await open(page, 'view=day&date=2026-11-23');
	await chip(page, 'Standup').click();
	const dialog = editor(page);
	await dialog.getByRole('button', { name: 'Delete', exact: true }).click();
	await dialog.getByRole('button', { name: 'This event' }).click();
	await expect(chip(page, 'Standup')).toHaveCount(0);

	await page.goto('/calendar?view=day&date=2026-11-30');
	await chip(page, 'Standup').click();
	await dialog.getByLabel('at', { exact: true }).first().fill('09:30');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await dialog.getByRole('button', { name: 'All events' }).click();
	await expect(dialog).toBeHidden();
	expect((await edits(page))[1]).toMatchObject({
		recurrenceId: '20261130T080000Z',
		scope: 'all',
		event: { start: '2026-11-30T09:30:00' }
	});
	await expect(chip(page, 'Standup').locator('.at')).toHaveText('10:30 AM');
	await page.goto('/calendar?view=day&date=2026-11-23');
	await expect(chip(page, 'Standup')).toHaveCount(0);

	await page.goto('/calendar?view=day&date=2026-12-07');
	await chip(page, 'Standup').click();
	await dialog.getByLabel('All day').check();
	await expect(
		dialog.getByText('only this occurrence can switch to or from all day')
	).toBeVisible();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog.getByRole('button', { name: 'All events' })).toBeDisabled();
	await expect(dialog.getByRole('button', { name: 'This and following' })).toBeDisabled();
	await dialog.getByRole('button', { name: 'Back' }).click();
	await expect(dialog.getByRole('button', { name: 'Save' })).toBeVisible();
});

test('an occurrence of an invited series can be declined alone', async ({ page }) => {
	await open(page, 'view=day&date=2027-03-08');
	await chip(page, 'Reading group').click();
	const dialog = editor(page);
	await dialog.getByLabel('Title').fill('Reading');
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog.getByRole('button', { name: 'This and following' })).toBeDisabled();
	await dialog.getByRole('button', { name: 'Back' }).click();
	await dialog.getByLabel('Title').fill('Reading group');
	await dialog.getByRole('button', { name: 'Delete', exact: true }).click();
	await dialog.getByRole('button', { name: 'This and following' }).click();
	await expect(dialog.getByText('apply a decline of the following occurrences')).toBeVisible();
	await dialog.getByRole('button', { name: 'Keep' }).click();
	await dialog.getByRole('button', { name: 'Delete', exact: true }).click();
	await dialog.getByRole('button', { name: 'This event' }).click();
	await expect(dialog.getByText('apply a decline of the following occurrences')).toHaveCount(0);
	await dialog.getByRole('button', { name: 'Delete and send decline' }).click();
	await expect(dialog).toBeHidden();
	await expect(chip(page, 'Reading group')).toHaveCount(0);
	expect((await edits(page))[0]).toMatchObject({
		kind: 'delete',
		recurrenceId: '20270308T170000Z',
		scope: 'this',
		sendDecline: true
	});
	await page.goto('/calendar?view=day&date=2027-03-15');
	await expect(chip(page, 'Reading group')).toBeVisible();
});
