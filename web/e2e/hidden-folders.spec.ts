import type { Page } from '@playwright/test';
import { expect, row, signIn, test } from './helpers.ts';

// WebKit does not route requests that go through the service worker, so refusing the PATCH with
// page.route only works when the worker is out of the way.
test.use({ serviceWorkers: 'block' });

function rail(page: Page) {
	return page.getByRole('navigation', { name: 'Mailboxes' });
}

/** The folder options of "Move to", opened on the first conversation of the inbox. */
async function moveTargets(page: Page): Promise<string[]> {
	await page.goto('/inbox');
	await expect(row(page, 0).locator('[data-loaded]')).toBeVisible();
	await page.getByRole('main').getByRole('listbox').focus();
	await page.keyboard.press('v');
	const picker = page.getByRole('dialog', { name: 'Move to' });
	await expect(picker.getByRole('option', { name: 'Projects/Foo' })).toBeVisible();
	const names = await picker
		.getByRole('option')
		.evaluateAll((els) => els.map((el) => el.getAttribute('aria-label') ?? ''));
	await page.keyboard.press('Escape');
	await expect(picker).toBeHidden();
	return names;
}

test('Show hidden folders brings Templates back everywhere and is kept by the server', async ({
	page,
	browser
}) => {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'inboxns' } });
	expect(resp.ok()).toBe(true);

	// Hidden by default: not in the sidebar, not a move target.
	expect(await moveTargets(page)).not.toContain('Templates');
	await expect(rail(page).getByRole('link', { name: 'Foo' })).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);

	await rail(page).getByRole('link', { name: 'Labels & folders' }).click();
	await expect(page.getByRole('heading', { name: 'Labels & folders', level: 1 })).toBeVisible();
	const toggle = page.getByRole('checkbox', { name: 'Show hidden folders' });
	await expect(toggle).not.toBeChecked();
	await toggle.check();
	// INBOX.Templates, shown by its path.
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveAttribute(
		'href',
		'/mailbox/23'
	);
	await expect
		.poll(
			async () =>
				(await (await page.request.get('/api/settings/folders')).json()) as { showHidden: boolean }
		)
		.toEqual({ showHidden: true });
	expect(await moveTargets(page)).toContain('Templates');
	expect(await rail(page).innerText()).not.toMatch(/INBOX[./]/);

	await page.reload();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toBeVisible();
	expect(await moveTargets(page)).toContain('Templates');

	// Another browser, no shared storage: the server's value applies.
	const other = await browser.newContext();
	try {
		const second = await other.newPage();
		await signIn(second);
		await second.goto('/settings/labels');
		await expect(second.getByRole('checkbox', { name: 'Show hidden folders' })).toBeChecked();
		await expect(rail(second).getByRole('link', { name: 'Templates' })).toBeVisible();

		await second.getByRole('checkbox', { name: 'Show hidden folders' }).uncheck();
		await expect(rail(second).getByRole('link', { name: 'Templates' })).toHaveCount(0);
	} finally {
		await other.close();
	}
	await page.reload();
	await expect(rail(page).getByRole('link', { name: 'Foo' })).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);
});

test('a refused change rolls the toggle back with a toast', async ({ page }) => {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'inboxns' } });
	expect(resp.ok()).toBe(true);
	await page.route('**/api/settings/folders', (route) =>
		route.request().method() === 'PATCH'
			? route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ error: 'unavailable', message: 'the server is busy' })
				})
			: route.fallback()
	);
	await page.goto('/settings/labels');
	const toggle = page.getByRole('checkbox', { name: 'Show hidden folders' });
	await toggle.click();
	await expect(page.locator('[data-toast]')).toContainText("Couldn't save “Show hidden folders”");
	await expect(toggle).not.toBeChecked();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);
});
