import type { Page } from '@playwright/test';
import { expect, signIn, test } from './helpers.ts';

/** The `inboxns` scenario: one account whose folders live under `INBOX.` (`.` delimiter). */
async function inboxNs(page: Page): Promise<void> {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'inboxns' } });
	expect(resp.ok()).toBe(true);
	await page.goto('/inbox');
	await expect(rail(page).getByRole('link', { name: 'Foo' })).toBeVisible();
}

function rail(page: Page) {
	return page.getByRole('navigation', { name: 'Mailboxes' });
}

function toast(page: Page, text: string | RegExp) {
	return page.locator('[data-toast]').filter({ hasText: text });
}

async function labelMenu(page: Page, label: string, item: 'Add sub-label' | 'Rename' | 'Delete') {
	const nav = rail(page);
	await nav.getByRole('button', { name: `Actions for ${label}`, exact: true }).click();
	await nav
		.getByRole('menu', { name: `Actions for ${label}` })
		.getByRole('menuitem', { name: item })
		.click();
}

test('INBOX. folders form a tree with a synthetic parent and no namespace text', async ({
	page
}) => {
	await inboxNs(page);
	const nav = rail(page);
	const projects = nav.getByRole('button', { name: 'Projects', exact: true });
	await expect(projects).toHaveAttribute('aria-expanded', 'true');
	// Synthetic: no link and no menu.
	await expect(nav.getByRole('link', { name: 'Projects' })).toHaveCount(0);
	await expect(nav.getByRole('button', { name: /^Actions for Projects/ })).toHaveCount(0);
	const children = nav.getByRole('list', { name: 'Projects', exact: true });
	await expect(children.getByRole('link')).toHaveText(['Bar', 'Foo']);
	// Housekeeping and name-only system folders stay out of the tree.
	await expect(nav.getByRole('link', { name: 'Templates' })).toHaveCount(0);
	await expect(nav.getByRole('link', { name: 'Trash' })).toHaveCount(0);
	await nav.getByRole('button', { name: 'More' }).click();
	await expect(nav.getByRole('link', { name: 'Trash' })).toHaveAttribute('href', '/mailbox/4');

	await expect(page.getByRole('link', { name: 'Inbox', exact: true })).toBeVisible();
	expect(await page.locator('body').innerText()).not.toMatch(/INBOX[./]/);

	// Clicking a tree entry only navigates.
	await children.getByRole('link', { name: 'Foo' }).click();
	await expect(page).toHaveURL(/\/mailbox\/21$/);
	await expect(children.getByRole('link', { name: 'Foo' })).toHaveAttribute('aria-current', 'page');
	await expect(page.getByText('Projects/Foo is empty')).toBeVisible();
	expect(await page.locator('body').innerText()).not.toMatch(/INBOX[./]/);
	await projects.click();
	await expect(projects).toHaveAttribute('aria-expanded', 'false');
	await expect(nav.getByRole('link', { name: 'Foo' })).toHaveCount(0);
});

test('parents collapse with aria-expanded and stay collapsed after a reload', async ({ page }) => {
	await inboxNs(page);
	const nav = rail(page);
	const work = nav.getByRole('button', { name: 'Toggle Work', exact: true });
	await expect(work).toHaveAttribute('aria-expanded', 'true');
	await expect(nav.getByRole('link', { name: '2026' })).toBeVisible();
	await work.click();
	await expect(work).toHaveAttribute('aria-expanded', 'false');
	await expect(nav.getByRole('link', { name: '2026' })).toHaveCount(0);
	await nav.getByRole('button', { name: 'Projects', exact: true }).click();
	await expect(nav.getByRole('link', { name: 'Foo' })).toHaveCount(0);

	await page.reload();
	await expect(nav.getByRole('link', { name: 'Work', exact: true })).toBeVisible();
	await expect(work).toHaveAttribute('aria-expanded', 'false');
	await expect(nav.getByRole('link', { name: '2026' })).toHaveCount(0);
	await expect(nav.getByRole('button', { name: 'Projects', exact: true })).toHaveAttribute(
		'aria-expanded',
		'false'
	);
	await expect(nav.getByRole('link', { name: 'Foo' })).toHaveCount(0);
	await work.click();
	await expect(nav.getByRole('link', { name: '2026' })).toBeVisible();
});

test('clicking a label navigates and applies nothing', async ({ page }) => {
	await inboxNs(page);
	await rail(page).getByRole('link', { name: '2026' }).click();
	await expect(page).toHaveURL(/\/label\/work%2F2026$/);
	await expect(page.getByText('Nothing labeled Work/2026')).toBeVisible();
	await expect(rail(page).getByRole('link', { name: '2026' })).toHaveAttribute(
		'aria-current',
		'page'
	);
	const state = (await (await page.request.get('/__mock/state')).json()) as { ops: unknown[] };
	expect(state.ops).toEqual([]);
});

test('deleting a parent label confirms every sub-label and removes them all', async ({ page }) => {
	await inboxNs(page);
	const nav = rail(page);
	await labelMenu(page, 'Work', 'Delete');
	const dialog = page.getByRole('dialog', { name: 'Delete label Work and 2 sub-labels?' });
	await expect(dialog).toContainText(
		'This removes the labels from all messages in every account: Work, Work/2026, Work/Hiring. Messages are not deleted.'
	);
	await dialog.getByRole('button', { name: 'Delete' }).click();
	await expect(dialog).toBeHidden();
	await expect(toast(page, 'Deleted label “Work” and 2 sub-labels')).toBeVisible();
	await expect(nav.getByRole('link', { name: 'Work', exact: true })).toHaveCount(0);
	await expect(nav.getByRole('link', { name: '2026' })).toHaveCount(0);
	await expect(nav.getByRole('link', { name: 'Hiring' })).toHaveCount(0);
	// No synthetic Work node is left behind.
	await expect(nav.getByRole('button', { name: 'Work', exact: true })).toHaveCount(0);
	await expect(nav.getByText('Work', { exact: true })).toHaveCount(0);
});

test('a leaf label asks with the short text', async ({ page }) => {
	await inboxNs(page);
	await labelMenu(page, 'Work/2026', 'Delete');
	const dialog = page.getByRole('dialog', { name: 'Delete label Work/2026?' });
	await expect(dialog).toContainText(
		'This removes it from all messages. Messages are not deleted.'
	);
	await dialog.getByRole('button', { name: 'Cancel' }).click();
	await expect(dialog).toBeHidden();
	await expect(rail(page).getByRole('link', { name: '2026' })).toBeVisible();
});

test('renaming a label into itself shows the 409 inline', async ({ page }) => {
	await inboxNs(page);
	await labelMenu(page, 'Work', 'Rename');
	const dialog = page.getByRole('dialog', { name: 'Rename label Work' });
	await dialog.getByLabel('New name').fill('Work/Old');
	await dialog.getByRole('button', { name: 'Rename' }).click();
	await expect(dialog.getByRole('alert')).toHaveText(
		'renaming the label to "Work/Old" would overlap with itself'
	);
	await expect(dialog).toBeVisible();
	await dialog.getByRole('button', { name: 'Cancel' }).click();
	await expect(rail(page).getByRole('link', { name: 'Work', exact: true })).toBeVisible();
});

test('rename and add sub-label work from the label menu', async ({ page }) => {
	await inboxNs(page);
	const nav = rail(page);
	await labelMenu(page, 'Work/2026', 'Add sub-label');
	const add = page.getByRole('dialog', { name: 'New label under Work/2026' });
	await add.getByLabel('Sub-label name').fill('Q1');
	await add.getByRole('button', { name: 'Create' }).click();
	await expect(add).toBeHidden();
	await expect(
		nav.getByRole('list', { name: 'Work/2026' }).getByRole('link', { name: 'Q1' })
	).toBeVisible();

	await labelMenu(page, 'Work', 'Rename');
	const rename = page.getByRole('dialog', { name: 'Rename label Work' });
	await rename.getByLabel('New name').fill('Job');
	await rename.getByRole('button', { name: 'Rename' }).click();
	await expect(rename).toBeHidden();
	await expect(nav.getByRole('link', { name: 'Job', exact: true })).toBeVisible();
	await expect(
		nav.getByRole('list', { name: 'Job/2026' }).getByRole('link', { name: 'Q1' })
	).toBeVisible();
	await expect(nav.getByRole('link', { name: 'Work', exact: true })).toHaveCount(0);
});

test('the synced setting brings hidden folders back', async ({ page }) => {
	await inboxNs(page);
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);
	const resp = await page.request.patch('/api/settings/folders', {
		data: { showHidden: true },
		headers: { 'X-Requested-With': 'tagmail' }
	});
	expect(resp.ok()).toBe(true);
	await page.reload();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveAttribute(
		'href',
		'/mailbox/23'
	);
});

test('several accounts: labels in one tree, folders per account group', async ({ page }) => {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'multi' } });
	expect(resp.ok()).toBe(true);
	await page.goto('/inbox');
	const nav = rail(page);
	const labels = nav.getByRole('list', { name: 'Labels', exact: true });
	await expect(labels.getByRole('link', { name: 'Shared' })).toBeVisible();
	await expect(labels.getByRole('link', { name: 'Berg' })).toBeVisible();
	await expect(labels.getByRole('link')).not.toContainText(['Projects', 'Suppliers']);
	const personal = nav.getByRole('list', { name: 'Personal' });
	const berg = nav.getByRole('list', { name: 'Bergmail' });
	await expect(personal.getByRole('link', { name: 'Projects' })).toBeVisible();
	await expect(personal.getByRole('link', { name: 'Suppliers' })).toHaveCount(0);
	await expect(berg.getByRole('link', { name: 'Suppliers' })).toBeVisible();
	await expect(berg.getByRole('link', { name: 'Projects' })).toHaveCount(0);
	await berg.getByRole('link', { name: 'Suppliers' }).click();
	await expect(page).toHaveURL(/\/mailbox\/16$/);
	await labels.getByRole('link', { name: 'Shared' }).click();
	await expect(page).toHaveURL(/\/label\/shared$/);
});

test('Settings delete confirmation lists the sub-labels and the toast reports them', async ({
	page
}) => {
	await inboxNs(page);
	await page.goto('/settings/labels');
	const work = page.locator('li[data-label="work"]');
	const sub = page.locator('li[data-label="work/2026"]');
	await expect(work).toBeVisible();
	await expect(sub).toBeVisible();
	await work.getByRole('button', { name: 'Delete' }).click();
	const confirm = work.getByRole('alert');
	await expect(confirm).toContainText(/Delete label Work and 2 sub-labels\?/);
	await expect(confirm).toContainText('Work, Work/2026, Work/Hiring');
	await work.getByRole('button', { name: 'Delete' }).click();
	await expect(toast(page, 'Deleted label “Work” and 2 sub-labels')).toBeVisible();
	await expect(work).toHaveCount(0);
	await expect(sub).toHaveCount(0);
	await expect(page.locator('li[data-label="work/hiring"]')).toHaveCount(0);
});
