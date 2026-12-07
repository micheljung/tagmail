import type { Page } from '@playwright/test';
import { expect, signIn, test } from './helpers.ts';

const field = (page: Page) => page.getByRole('search').getByRole('searchbox');

test('the header searches the section it is in, and starts empty in each', async ({ page }) => {
	await signIn(page);
	await page.goto('/inbox');
	await expect(field(page)).toHaveAccessibleName('Search mail');
	await field(page).fill('left unsent');
	await page.getByRole('link', { name: 'Contacts' }).first().click();
	await expect(page).toHaveURL(/\/contacts$/);
	await expect(field(page)).toHaveAccessibleName('Search contacts');
	await expect(field(page)).toHaveValue('');
	await field(page).fill('nobody');
	await field(page).press('ArrowDown');
	await expect(field(page)).toBeFocused();
	await page.getByRole('link', { name: 'Mail' }).first().click();
	await expect(page).toHaveURL(/\/inbox$/);
	await expect(field(page)).toHaveValue('');
	await page.goto('/contacts');
	await field(page).fill('maya');
	await page.getByRole('link', { name: 'Calendar' }).first().click();
	await expect(page).toHaveURL(/\/calendar/);
	await expect(field(page)).toHaveAccessibleName('Search events');
	await expect(field(page)).toHaveValue('');
	await page.goto('/settings/labels');
	await expect(field(page)).toHaveAccessibleName('Search settings');
});

test('the calendar search lists matching events within a year and opens them', async ({ page }) => {
	await page.clock.setFixedTime(new Date('2026-12-01T12:00:00Z'));
	await signIn(page);
	await page.request.post('/__mock/caldav', { data: { scenario: 'configured' } });
	await page.goto('/calendar');
	await field(page).fill('main st');
	const results = page.getByRole('list', { name: 'Matching events' });
	await expect(results.locator('[data-event]')).toHaveCount(1);
	await expect(results.locator('[data-event="dentist"]')).toContainText('Dentist');
	await expect(page.getByRole('status').filter({ hasText: 'within a year' })).toHaveText(
		'1 event within a year of today'
	);
	await expect(page.getByRole('navigation', { name: 'Calendar view' })).toBeHidden();

	await field(page).press('ArrowDown');
	await expect(results.locator('[data-event="dentist"]')).toBeFocused();
	await page.keyboard.press('Enter');
	await expect(page.locator('dialog[open]')).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(page.locator('dialog[open]')).toHaveCount(0);

	await field(page).fill('standup');
	await expect(results.locator('[data-event="standup"]').first()).toBeVisible();
	await field(page).fill('nothing like this');
	await expect(page.getByRole('status').filter({ hasText: 'No events' })).toHaveText(
		'No events match “nothing like this” within a year of today'
	);
	await field(page).press('Escape');
	await expect(field(page)).toHaveValue('');
	await expect(page.getByRole('navigation', { name: 'Calendar view' })).toBeVisible();
});

test('the settings search jumps to a section', async ({ page }) => {
	await signIn(page);
	await page.goto('/settings/labels');
	await field(page).fill('signature');
	const hits = page.getByRole('list', { name: 'Settings' });
	await expect(hits.getByRole('link')).toHaveText([/Send mail as\s*Personal/]);
	await field(page).press('Enter');
	await expect(page).toHaveURL(/\/settings\/accounts\/1$/);
	await expect(page.getByRole('heading', { name: 'Send mail as' })).toBeInViewport();
	await expect(field(page)).toHaveValue('');

	await field(page).fill('pass');
	await field(page).press('ArrowDown');
	const first = hits.getByRole('link').first();
	await expect(first).toBeFocused();
	await expect(first).toContainText('Passkeys');
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(/\/settings\/devices$/);
	await expect(page.getByRole('heading', { name: 'Passkeys' })).toBeInViewport();

	// Short enough that the last section is out of view until the search scrolls to it.
	await page.setViewportSize({ width: 1280, height: 480 });
	await field(page).fill('delete account');
	await field(page).press('Enter');
	await expect(page).toHaveURL(/\/settings\/accounts\/1$/);
	const heading = page.getByRole('heading', { name: 'Delete account' });
	await expect(heading).toBeInViewport();
	await expect
		.poll(() => page.locator('main .settings').evaluate((el) => el.scrollTop))
		.toBeGreaterThan(0);

	await field(page).fill('zzz');
	await expect(page.getByText('No settings match “zzz”')).toBeVisible();
});
