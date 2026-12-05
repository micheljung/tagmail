import type { Page } from '@playwright/test';
import { ACCOUNT_A } from './mock/accounts.ts';
import { ACCOUNT_B } from './mock/fixture.ts';
import { expect, signIn, test } from './helpers.ts';

/** A server that rejects the login: the nav warns on any page and leads to the fix. */

const REASON = '[AUTHENTICATIONFAILED] Authentication failed.';
/** The app polls the status every 5 s; the warning shows on the next poll. */
const POLLED = { timeout: 12_000 };

async function rejectLogin(page: Page, accountId: number): Promise<void> {
	const resp = await page.request.post('/__mock/auth-failed', {
		data: { accountId, reason: REASON }
	});
	expect(resp.ok()).toBe(true);
}

function nav(page: Page) {
	return page.getByRole('navigation', { name: 'Mailboxes' });
}

function badge(page: Page, account: string) {
	return page.getByRole('link', { name: `${account}: sign-in failed, fix` });
}

test('a rejected login shows in the nav; the account page leads to a new password', async ({
	page
}) => {
	await signIn(page);
	await page.goto('/inbox');
	await expect(nav(page).getByRole('link', { name: 'Accounts', exact: true })).toBeVisible();
	await expect(badge(page, 'Personal')).toHaveCount(0);

	await rejectLogin(page, ACCOUNT_A);
	const link = badge(page, 'Personal');
	await expect(link).toBeVisible(POLLED);
	await expect(link).toHaveText('Sign-in failed');
	await expect(link).toHaveAttribute('href', `/settings/accounts/${ACCOUNT_A}`);

	await link.focus();
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(`/settings/accounts/${ACCOUNT_A}`);
	const panel = page.getByRole('alert').filter({ hasText: 'Sign-in failed' });
	await expect(panel).toContainText(
		'imap.tagmail.test rejected the sign-in. The password may have changed.'
	);
	await expect(panel).toContainText(`Details: ${REASON}`);
	const password = page.getByLabel('Password', { exact: true });
	await expect(password).toBeFocused();

	await page.getByRole('button', { name: 'Test connection' }).click();
	const result = page.getByRole('list', { name: 'Connection test' });
	await expect(result).toContainText(
		'imap.tagmail.test rejected the sign-in. The password may have changed.'
	);

	await password.fill('a-new-password');
	await page.getByRole('button', { name: 'Save', exact: true }).click();
	await expect(panel).toHaveCount(0);
	await expect(badge(page, 'Personal')).toHaveCount(0);
	await expect(page.getByText('Up to date')).toBeVisible();
});

test('with several accounts only the failing one carries the warning', async ({ page }) => {
	await signIn(page);
	await page.request.post('/__mock/scenario', { data: { name: 'multi' } });
	await rejectLogin(page, ACCOUNT_B);
	await page.goto('/calendar');

	await expect(badge(page, 'Bergmail')).toHaveAttribute('href', `/settings/accounts/${ACCOUNT_B}`);
	await expect(badge(page, 'Bergmail')).toHaveText('Bergmail: sign-in failed');
	await expect(badge(page, 'Personal')).toHaveCount(0);

	await page.goto('/inbox');
	const group = nav(page).getByRole('button', { name: /Bergmail/ });
	await expect(group.getByRole('img', { name: 'Sign-in failed' })).toBeVisible();
	await expect(
		nav(page)
			.getByRole('button', { name: /Personal/ })
			.getByRole('img', { name: 'Sign-in failed' })
	).toHaveCount(0);

	await page.goto('/settings/accounts');
	const row = page.locator(`li[data-account="${ACCOUNT_B}"]`);
	await expect(row).toContainText('Sign-in failed');
	await expect(row).toContainText('imap.bergmail.example rejected the sign-in.');
	await expect(
		page.locator(`li[data-account="${ACCOUNT_A}"]`).getByRole('link', { name: 'Edit' })
	).toBeVisible();
	await row.getByRole('link', { name: 'Bergmail: sign-in failed, fix' }).click();
	await expect(page).toHaveURL(`/settings/accounts/${ACCOUNT_B}`);
	await expect(page.getByRole('alert').filter({ hasText: 'Sign-in failed' })).toBeVisible();
});

test('a Google account focuses its reconnect button only after the provider lookup answers', async ({
	page
}) => {
	await signIn(page);
	let release!: () => void;
	const held = new Promise<void>((resolve) => (release = resolve));
	await page.route('**/api/oauth/providers', async (route) => {
		await held;
		await route.fulfill({ json: { google: true } });
	});
	await page.route('**/api/accounts', async (route) => {
		const res = await route.fetch();
		const body = (await res.json()) as { accounts: { authMethod: string }[] };
		const accounts = body.accounts.map((a) => ({ ...a, authMethod: 'oauth_google' }));
		await route.fulfill({ response: res, json: { accounts } });
	});
	await rejectLogin(page, ACCOUNT_A);
	await page.goto(`/settings/accounts/${ACCOUNT_A}`);

	const panel = page.getByRole('alert').filter({ hasText: 'Sign-in failed' });
	await expect(panel).toBeVisible();
	const reconnect = panel.getByRole('button', { name: 'Reconnect Google' });
	await expect(reconnect).toBeVisible();
	await expect(reconnect).not.toBeFocused();
	release();
	await expect(reconnect).toBeFocused();
});
