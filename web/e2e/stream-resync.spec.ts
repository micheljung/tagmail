import type { Page } from '@playwright/test';
import type { OpDto } from '../../packages/api-types/src/index.ts';
import { expect, openInbox, row, signIn, test } from './helpers.ts';
import { invitationThread } from './mock/calendar.ts';
import { NOW } from './mock/fixture.ts';

const HOUR_PX = 48;

/**
 * Holds `/api/events` until the returned release is called, so changes
 * committed after the page loaded but before the stream opened are never
 * pushed: the page must catch up once it opens.
 */
async function holdStream(page: Page): Promise<() => void> {
	let release!: () => void;
	const held = new Promise<void>((resolve) => (release = resolve));
	await page.route(/\/api\/events(\?|$)/, async (route) => {
		await held;
		await route.continue();
	});
	return release;
}

/** Waits until the server lists no unsettled op; the held stream cannot report it. */
async function settled(page: Page): Promise<void> {
	await expect
		.poll(async () => {
			const { ops } = (await (await page.request.get('/api/ops')).json()) as { ops: OpDto[] };
			return ops.length;
		})
		.toBe(0);
}

test('mail delivered before the stream opens shows without a reload', async ({ page }) => {
	const release = await holdStream(page);
	await openInbox(page);
	await page.request.post('/__mock/new-mail', { data: { subject: 'Missed by the stream' } });
	release();
	await expect(row(page, 0).locator('.subject')).toHaveText('Missed by the stream');
});

test.describe('calendar', () => {
	test.use({ locale: 'en-US', timezoneId: 'Europe/Zurich' });

	test('an event saved and settled before the stream opens shows', async ({ page }) => {
		await page.clock.setFixedTime(new Date(NOW * 1000));
		const release = await holdStream(page);
		await signIn(page);
		await page.request.post('/__mock/caldav', { data: { scenario: 'configured' } });
		await page.goto('/calendar?view=week&date=2026-11-25');
		const day = page.locator('.column[data-day="2026-11-26"]');
		await day.locator('.blank').click({ position: { x: 20, y: 10 * HOUR_PX + 30 } });
		const dialog = page.getByRole('dialog', { name: /event/ });
		await expect(dialog.getByLabel('Title')).toBeFocused();
		await page.keyboard.type('Planning');
		await dialog.getByRole('button', { name: 'Save' }).click();
		await expect(dialog).toBeHidden();
		await settled(page);

		release();
		await expect(day.locator('[data-event]', { hasText: 'Planning' })).toBeVisible();
	});
});

test('a reply settled before the stream opens is not left sending', async ({ page }) => {
	const release = await holdStream(page);
	await signIn(page);
	await page.goto(`/thread/${invitationThread('request')}`);
	const card = page.getByRole('region', { name: 'Calendar invitation' });
	await card.getByRole('button', { name: 'Accept' }).click();
	await expect(card.getByRole('status')).toContainText('Sending reply…');
	await settled(page);

	release();
	await expect(card.getByRole('status')).toHaveText('You accepted');
});
