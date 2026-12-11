import { expect, signIn, test } from './helpers.ts';

const APP_UA =
	'Mozilla/5.0 (Linux; Android 15; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Mobile Safari/537.36 TagmailAndroid/0.1.0';

test.describe('in the Android app', () => {
	test.use({ userAgent: APP_UA });

	test('?mailto= opens a draft with the fields and leaves the URL clean', async ({ page }) => {
		await signIn(page);
		await page.goto(
			'/inbox?mailto=' + encodeURIComponent('mailto:a@b.ch?cc=c@d.ch&subject=Hi&body=x')
		);
		const win = page.locator('section.window');
		await expect(win).toBeVisible();
		await expect(win.locator('.chip')).toHaveCount(2);
		await expect(win.getByLabel('Subject')).toHaveValue('Hi');
		await expect(win.getByRole('textbox', { name: 'Message body' })).toHaveText('x');
		await expect.poll(() => new URL(page.url()).search).toBe('');
	});

	test('Settings → Notifications is managed by the app', async ({ page }) => {
		await signIn(page);
		await page.goto('/settings/notifications');
		await expect(page.locator('[data-push-state="app"]')).toHaveText(
			'Notifications are managed by the Tagmail app.'
		);
		await expect(page.getByRole('button', { name: 'Enable notifications' })).toHaveCount(0);
		await expect(page.locator('a[data-app-settings]')).toHaveAttribute(
			'href',
			'tagmail-app://notifications'
		);
	});
});

test('?mailto= with another scheme opens nothing', async ({ page }) => {
	await signIn(page);
	await page.goto('/inbox?mailto=' + encodeURIComponent('https://example.com'));
	await expect.poll(() => new URL(page.url()).search).toBe('');
	await expect(page.locator('section.window')).toHaveCount(0);
});
