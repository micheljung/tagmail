import type { Page } from '@playwright/test';
import { ACCOUNT_A } from './mock/accounts.ts';
import { expect, signIn, test } from './helpers.ts';

/** Signing in works but every sync attempt fails: the nav warns and the account page explains. */

/** The app polls the status every 5 s; the warning shows on the next poll. */
const POLLED = { timeout: 12_000 };

async function failSync(page: Page, accountId: number, error: string | null): Promise<void> {
	const resp = await page.request.post('/__mock/sync-failing', { data: { accountId, error } });
	expect(resp.ok()).toBe(true);
}

test('a sync that keeps failing shows in the nav and names the error on the account page', async ({
	page
}) => {
	await signIn(page);
	await page.goto('/inbox');
	const link = page.getByRole('link', { name: 'Personal: sync keeps failing, check' });
	await expect(link).toHaveCount(0);

	await failSync(page, ACCOUNT_A, 'timed out');
	await expect(link).toBeVisible(POLLED);
	await expect(link).toHaveText('Sync keeps failing');
	await link.click();
	await expect(page).toHaveURL(`/settings/accounts/${ACCOUNT_A}`);
	const panel = page.getByRole('alert').filter({ hasText: 'Sync keeps failing' });
	await expect(panel).toContainText(
		'Signing in to imap.tagmail.test works, but syncing has failed several times in a row.'
	);
	await expect(panel).toContainText('Details: timed out');

	await page.goto('/settings/accounts');
	const row = page.locator(`li[data-account="${ACCOUNT_A}"]`);
	await expect(row).toContainText('Sync keeps failing');
	await expect(row).toContainText('Last error: timed out.');
	await expect(row.getByRole('link', { name: 'Personal: sync keeps failing, check' })).toHaveText(
		'Check'
	);

	await failSync(page, ACCOUNT_A, null);
	await expect(row).toContainText('Up to date', POLLED);
	await expect(link).toHaveCount(0);
});
