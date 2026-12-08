import type { Page } from '@playwright/test';
import { expect, signIn, test } from './helpers.ts';

function rail(page: Page) {
	return page.getByRole('navigation', { name: 'Mailboxes' });
}

test('the rail shows the unread threads of the inbox and of each folder, none for Trash', async ({
	page
}) => {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'inboxns' } });
	expect(resp.ok()).toBe(true);
	for (const [id, unread] of [
		[1, 12],
		[21, 3],
		[4, 5]
	]) {
		const set = await page.request.post('/__mock/mailbox-unread', { data: { id, unread } });
		expect(set.ok()).toBe(true);
	}
	await page.goto('/inbox');

	await expect(rail(page).getByRole('link', { name: 'Inbox' })).toContainText('12');
	const foo = rail(page).getByRole('link', { name: 'Foo' });
	await expect(foo.getByLabel('3 unread')).toHaveText('3');
	// A folder without unread mail shows no count.
	await expect(
		rail(page)
			.getByRole('link', { name: 'Bar' })
			.getByLabel(/unread/)
	).toHaveCount(0);

	await rail(page).getByRole('button', { name: 'More' }).click();
	await expect(
		rail(page)
			.getByRole('link', { name: 'Trash' })
			.getByLabel(/unread/)
	).toHaveCount(0);
});
