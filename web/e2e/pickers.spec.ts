import type { Locator, Page } from '@playwright/test';
import { expect, row, signIn, test } from './helpers.ts';

/** The `inboxns` scenario: one account whose folders live under `INBOX.` (`.` delimiter). */
async function inboxNs(page: Page, url: string): Promise<void> {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'inboxns' } });
	expect(resp.ok()).toBe(true);
	await page.goto(url);
	await expect(row(page, 0).locator('[data-loaded]')).toBeVisible();
	await page.getByRole('main').getByRole('listbox').focus();
}

async function ops(
	page: Page
): Promise<{ kind: string; label: string | null; mailboxId: number | null }[]> {
	const state = (await (await page.request.get('/__mock/state')).json()) as {
		ops: { kind: string; label: string | null; mailboxId: number | null }[];
	};
	return state.ops;
}

/** Left edge of a row's name, to compare indentation. */
async function nameX(item: Locator): Promise<number> {
	const box = await item.locator('.name').boundingBox();
	expect(box).not.toBeNull();
	return box!.x;
}

const VIEWS = [
	{ from: 'a mailbox view', url: '/mailbox/1', system: ['Sent', 'Trash'] },
	{ from: 'a label view', url: '/label/finance', system: ['Inbox', 'Sent', 'Trash'] }
];

for (const { from, url, system } of VIEWS) {
	test(`from ${from}, Move to lists system mailboxes and the folder tree, no labels`, async ({
		page
	}) => {
		await inboxNs(page, url);
		await page.keyboard.press('v');
		const picker = page.getByRole('dialog', { name: 'Move to' });
		await expect(picker).toBeVisible();
		// The open mailbox is no target; hidden Templates and every label stay out.
		await expect(picker.getByRole('option')).toHaveText([...system, 'Bar', 'Foo']);
		const projects = picker.locator('li.group', { hasText: 'Projects' });
		await expect(projects).toHaveAttribute('data-depth', '0');
		const foo = picker.getByRole('option', { name: 'Projects/Foo', exact: true });
		await expect(foo).toHaveAttribute('data-depth', '1');
		expect(await nameX(foo)).toBeGreaterThan(await nameX(projects));
		const text = await picker.innerText();
		for (const label of ['Work', '2026', 'Finance', 'Templates']) expect(text).not.toContain(label);
		expect(text).not.toMatch(/INBOX[./]/);

		await foo.click();
		await expect(picker).toBeHidden();
		await expect
			.poll(async () => (await ops(page)).map((o) => ({ kind: o.kind, mailboxId: o.mailboxId })))
			.toEqual([{ kind: 'move', mailboxId: 21 }]);
	});

	test(`from ${from}, Label as lists the label tree and adds a sub-label by key`, async ({
		page
	}) => {
		await inboxNs(page, url);
		await page.keyboard.press('l');
		const picker = page.getByRole('dialog', { name: 'Label as' });
		await expect(picker).toBeVisible();
		await expect(picker.getByRole('option')).toHaveText([
			'Clients',
			'Family',
			'Finance',
			'Newsletters',
			'Receipts',
			'Side project',
			'Travel',
			'Work',
			'2026',
			'Hiring'
		]);
		const work = picker.getByRole('option', { name: 'Work', exact: true });
		const sub = picker.getByRole('option', { name: 'Work/2026', exact: true });
		await expect(work).toHaveAttribute('data-depth', '0');
		await expect(sub).toHaveAttribute('data-depth', '1');
		expect(await nameX(sub)).toBeGreaterThan(await nameX(work));
		const text = await picker.innerText();
		for (const folder of ['Projects', 'Foo', 'Bar', 'Templates', 'Sent', 'Trash', 'Inbox']) {
			expect(text).not.toContain(folder);
		}
		expect(text).not.toMatch(/INBOX[./]/);

		await sub.click();
		await expect(sub).toHaveAttribute('aria-checked', 'true');
		await picker.getByRole('button', { name: 'Apply' }).click();
		await expect(picker).toBeHidden();
		await expect
			.poll(async () => (await ops(page)).map((o) => ({ kind: o.kind, label: o.label })))
			.toEqual([{ kind: 'label.add', label: 'work/2026' }]);
	});
}

test('a filter lists matches flat by their whole path', async ({ page }) => {
	await inboxNs(page, '/inbox');
	await page.keyboard.press('v');
	const move = page.getByRole('dialog', { name: 'Move to' });
	await page.keyboard.type('foo');
	await expect(move.getByRole('option')).toHaveText(['Projects/Foo']);
	await page.keyboard.press('Escape');
	await expect(move).toBeHidden();

	await page.keyboard.press('l');
	const label = page.getByRole('dialog', { name: 'Label as' });
	await page.keyboard.type('2026');
	await expect(label.getByRole('option')).toHaveText(['Work/2026', 'Create “2026”']);
});

test('Label as creates a label with a slash and shows a 422 inline', async ({ page }) => {
	await inboxNs(page, '/inbox');
	await page.keyboard.press('l');
	const picker = page.getByRole('dialog', { name: 'Label as' });
	await page.keyboard.type('Work//Q1');
	await picker.getByRole('option', { name: 'Create “Work//Q1”' }).click();
	await expect(picker.getByRole('alert')).toHaveText(
		'label name "Work//Q1" has an empty path segment'
	);
	await expect(picker).toBeVisible();

	await page.getByRole('combobox', { name: 'Label name' }).fill('Work/2027');
	await picker.getByRole('option', { name: 'Create “Work/2027”' }).click();
	await expect(picker).toBeHidden();
	const rail = page.getByRole('navigation', { name: 'Mailboxes' });
	await expect(
		rail.getByRole('list', { name: 'Work', exact: true }).getByRole('link', { name: '2027' })
	).toBeVisible();
	await expect
		.poll(async () => (await ops(page)).map((o) => ({ kind: o.kind, label: o.label })))
		.toEqual([{ kind: 'label.add', label: 'work/2027' }]);
});

test('sidebar, pickers and search hints show no INBOX. namespace text', async ({ page }) => {
	await inboxNs(page, '/inbox');
	const namespace = /INBOX[./]/;
	expect(await page.getByRole('navigation', { name: 'Mailboxes' }).innerText()).not.toMatch(
		namespace
	);
	await page.keyboard.press('v');
	const move = page.getByRole('dialog', { name: 'Move to' });
	await expect(move.getByRole('option', { name: 'Projects/Foo' })).toBeVisible();
	expect(await move.innerText()).not.toMatch(namespace);
	await page.keyboard.press('Escape');
	await page.keyboard.press('l');
	const label = page.getByRole('dialog', { name: 'Label as' });
	await expect(label.getByRole('option', { name: 'Work/2026' })).toBeVisible();
	expect(await label.innerText()).not.toMatch(namespace);
	await page.keyboard.press('Escape');
	await expect(label).toBeHidden();

	const search = page.getByRole('searchbox', { name: 'Search mail' });
	await search.fill('in:Projects/Foo');
	await expect(page.locator('#search-hints')).toBeVisible();
	expect(await page.getByRole('search').innerText()).not.toMatch(namespace);
	await search.press('Enter');
	await expect(page).toHaveURL(/\/search\?q=in%3AProjects%2FFoo$/);
	expect(await page.locator('body').innerText()).not.toMatch(namespace);
});
