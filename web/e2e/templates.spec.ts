import type { Page } from '@playwright/test';
import { asDesktop, expect, signIn, test } from './helpers.ts';

const TEMPLATES = 23;
const FOO = 21;
const CONFIRM_2 =
	'Templates contains 2 messages. Horde and Thunderbird use this folder for message templates; deleting it removes them for both.';

interface FolderRequest {
	id: number;
	kind: 'delete' | 'convert';
	body: { expectedMessages?: number; labelName?: string };
}

/** The `inboxns` scenario: Templates hidden, Projects/Foo (3 messages) and Projects/Bar. */
async function inboxNs(page: Page): Promise<void> {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'inboxns' } });
	expect(resp.ok()).toBe(true);
}

async function folderMode(page: Page, data: Record<string, unknown>): Promise<void> {
	expect((await page.request.post('/__mock/folder-jobs', { data })).ok()).toBe(true);
}

async function requests(page: Page): Promise<FolderRequest[]> {
	return (
		(await (await page.request.get('/__mock/folders')).json()) as { requests: FolderRequest[] }
	).requests;
}

function rail(page: Page) {
	return page.getByRole('navigation', { name: 'Mailboxes' });
}

function toast(page: Page, text: string | RegExp) {
	return page.locator('[data-toast]').filter({ hasText: text });
}

function hiddenFolders(page: Page) {
	return page.getByRole('list', { name: 'Hidden folders' });
}

function templatesRow(page: Page) {
	return hiddenFolders(page).locator(`[data-folder="${TEMPLATES}"]`);
}

async function openConvert(page: Page, path = 'Projects/Foo') {
	await rail(page)
		.getByRole('button', { name: `Folder actions for ${path}`, exact: true })
		.click();
	await rail(page)
		.getByRole('menu', { name: `Folder actions for ${path}` })
		.getByRole('menuitem', { name: 'Convert to label…' })
		.click();
	const dialog = page.getByRole('dialog', { name: `Convert ${path} to a label` });
	await expect(dialog).toBeVisible();
	return dialog;
}

test('Templates stays hidden until shown and is deleted after a confirmation naming Horde and Thunderbird', async ({
	page
}) => {
	await inboxNs(page);
	await page.goto('/settings/labels');
	await expect(rail(page).getByRole('link', { name: 'Foo' })).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);

	// Settings lists hidden folders, with their count, even while they are not shown.
	await expect(templatesRow(page)).toContainText('Templates');
	await expect(templatesRow(page)).toContainText('2 messages');
	await page.getByRole('checkbox', { name: 'Show hidden folders' }).check();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveAttribute(
		'href',
		`/mailbox/${TEMPLATES}`
	);

	await templatesRow(page).getByRole('button', { name: 'Delete folder' }).click();
	await expect(templatesRow(page).getByRole('alert')).toHaveText(CONFIRM_2);

	// Another client added mail since the list loaded: the server refuses the stale count.
	await page.request.post('/__mock/mailbox-messages', {
		data: { id: TEMPLATES, messages: 5 }
	});
	await templatesRow(page).getByRole('button', { name: 'Delete', exact: true }).click();
	await expect(templatesRow(page).getByRole('alert')).toHaveText(
		'This folder changed and now has 5 messages. Review and confirm again. Templates contains 5 messages. Horde and Thunderbird use this folder for message templates; deleting it removes them for both.'
	);
	await templatesRow(page).getByRole('button', { name: 'Delete', exact: true }).click();

	await expect(page.getByRole('heading', { name: 'Hidden folders' })).toHaveCount(0);
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);
	await expect(toast(page, 'Deleted folder Templates')).toBeVisible();
	expect(await requests(page)).toEqual([
		{ id: TEMPLATES, kind: 'delete', body: { expectedMessages: 2 } },
		{ id: TEMPLATES, kind: 'delete', body: { expectedMessages: 5 } }
	]);
	const boxes = (await (await page.request.get('/api/mailboxes')).json()) as { id: number }[];
	expect(boxes.map((b) => b.id)).not.toContain(TEMPLATES);
});

test('a delete the server finds changed deletes nothing and offers to try again', async ({
	page
}) => {
	await inboxNs(page);
	await folderMode(page, { mode: 'changed', messages: 4, hold: true });
	await page.goto('/settings/labels');
	await templatesRow(page).getByRole('button', { name: 'Delete folder' }).click();
	await templatesRow(page).getByRole('button', { name: 'Delete', exact: true }).click();
	await expect(templatesRow(page).getByRole('status')).toContainText(
		'Deleting on the server · Starting…'
	);
	await expect(templatesRow(page).getByRole('button', { name: 'Delete folder' })).toBeDisabled();
	await page.request.post('/__mock/folder-jobs/release');

	await expect(templatesRow(page).getByRole('status')).toHaveText(
		'Nothing was deleted: the folder changed on the server (4 messages). Try again.'
	);
	await expect(templatesRow(page)).toContainText('4 messages');
	await templatesRow(page).getByRole('button', { name: 'Try again' }).click();
	await expect(templatesRow(page).getByRole('alert')).toHaveText(
		'Templates contains 4 messages. Horde and Thunderbird use this folder for message templates; deleting it removes them for both.'
	);
	await templatesRow(page).getByRole('button', { name: 'Delete', exact: true }).click();
	await expect(page.getByRole('heading', { name: 'Hidden folders' })).toHaveCount(0);
	expect((await requests(page)).map((r) => r.body.expectedMessages)).toEqual([2, 4]);
});

test('a failed delete shows the server error', async ({ page }) => {
	await inboxNs(page);
	await folderMode(page, { mode: 'fail' });
	await page.goto('/settings/labels');
	await templatesRow(page).getByRole('button', { name: 'Delete folder' }).click();
	await templatesRow(page).getByRole('button', { name: 'Delete', exact: true }).click();
	await expect(templatesRow(page).getByRole('status')).toHaveText(
		"Couldn't delete Templates: imap: NO [CANNOT] Mailbox is in use"
	);
	await expect(templatesRow(page).getByRole('button', { name: 'Delete folder' })).toBeEnabled();
});

test('deleting the folder behind an open view goes to the inbox with a toast', async ({
	page,
	context
}) => {
	await inboxNs(page);
	await page.request.patch('/api/settings/folders', {
		data: { showHidden: true },
		headers: { 'X-Requested-With': 'tagmail' }
	});
	await page.goto(`/mailbox/${TEMPLATES}`);
	await expect(page.getByText('Templates is empty')).toBeVisible();

	const settings = await context.newPage();
	await settings.goto('/settings/labels');
	await templatesRow(settings).getByRole('button', { name: 'Delete folder' }).click();
	await templatesRow(settings).getByRole('button', { name: 'Delete', exact: true }).click();
	await expect(settings.getByRole('heading', { name: 'Hidden folders' })).toHaveCount(0);

	await expect(page).toHaveURL(/\/inbox$/);
	await expect(toast(page, 'Folder Templates was deleted')).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Templates' })).toHaveCount(0);
	await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
	await settings.close();
});

test('Convert to label prefills the path, validates the name and merges into an existing label', async ({
	page
}) => {
	await inboxNs(page);
	await page.goto('/inbox');
	const dialog = await openConvert(page);
	const name = dialog.getByRole('textbox', { name: 'Label name' });
	await expect(name).toHaveValue('Projects/Foo');
	await expect(dialog).toContainText('3 messages get the label and move to Archive');
	await expect(dialog).toContainText('Messages flagged \\Deleted move to Archive still flagged');
	await expect(dialog).toContainText('Horde and Thunderbird show the label as a keyword');
	await expect(dialog.getByRole('status')).toHaveCount(0);

	// Checked here first: no empty segment.
	await name.fill('Projects//Foo');
	await dialog.getByRole('button', { name: 'Convert' }).click();
	await expect(dialog.getByRole('alert')).toHaveText(
		'A label name can’t have an empty part: remove the extra “/”.'
	);
	await expect(name).toHaveAttribute('aria-invalid', 'true');
	expect(await requests(page)).toEqual([]);

	// The server's 422 (the keyword would be too long) shows inline too.
	await name.fill(`Projects/${'ä'.repeat(40)}`);
	await dialog.getByRole('button', { name: 'Convert' }).click();
	await expect(dialog.getByRole('alert')).toContainText('over the limit of 200');
	await expect(name).toHaveAttribute('aria-invalid', 'true');

	await name.fill('work');
	await expect(dialog.getByRole('status')).toHaveText('This merges into existing label “Work”.');
	await dialog.getByRole('button', { name: 'Convert' }).click();
	await expect(dialog).toBeHidden();
	await expect(toast(page, 'Converted Projects/Foo to the label work')).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Foo' })).toHaveCount(0);
	await expect(page).toHaveURL(/\/inbox$/);
	const sent = await requests(page);
	expect(sent.at(-1)).toEqual({
		id: FOO,
		kind: 'convert',
		body: { labelName: 'work', expectedMessages: 3 }
	});
	const labels = (await (await page.request.get('/api/labels')).json()) as { key: string }[];
	expect(labels.filter((l) => l.key === 'work')).toHaveLength(1);
});

test('a changed folder re-confirms the conversion with the live count', async ({ page }) => {
	await inboxNs(page);
	await page.goto('/inbox');
	const dialog = await openConvert(page);
	await page.request.post('/__mock/mailbox-messages', { data: { id: FOO, messages: 7 } });
	await dialog.getByRole('button', { name: 'Convert' }).click();
	await expect(dialog.getByRole('alert')).toHaveText(
		'This folder changed and now has 7 messages. Review and confirm again.'
	);
	await expect(dialog).toContainText('7 messages get the label');
	await dialog.getByRole('button', { name: 'Convert' }).click();
	await expect(dialog).toBeHidden();
	expect((await requests(page)).map((r) => r.body.expectedMessages)).toEqual([3, 7]);
});

test('converting the open folder moves the view to the new label with a toast', async ({
	page
}) => {
	await inboxNs(page);
	await page.goto(`/mailbox/${FOO}`);
	await expect(page.getByText('Projects/Foo is empty')).toBeVisible();
	const dialog = await openConvert(page);
	await dialog.getByRole('textbox', { name: 'Label name' }).fill('Clients/Foo');
	await dialog.getByRole('button', { name: 'Convert' }).click();
	await expect(dialog).toBeHidden();

	await expect(page).toHaveURL(/\/label\/clients%2Ffoo$/);
	await expect(toast(page, 'Folder Projects/Foo is now the label Clients/Foo')).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Foo', exact: true })).toHaveAttribute(
		'aria-current',
		'page'
	);
	await expect(rail(page).locator(`[data-folder="${FOO}"]`)).toHaveCount(0);
	await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
});

test('Convert is not offered on system folders, synthetic nodes or Gmail-mode accounts', async ({
	page
}) => {
	await inboxNs(page);
	await page.goto('/inbox');
	const nav = rail(page);
	await expect(
		nav.getByRole('button', { name: 'Folder actions for Projects/Bar', exact: true })
	).toHaveCount(1);
	// The synthetic Projects parent and the role folders (More) have no menu.
	await expect(nav.getByRole('button', { name: /^Folder actions for Projects$/ })).toHaveCount(0);
	await nav.getByRole('button', { name: 'More' }).click();
	await expect(nav.getByRole('link', { name: 'Trash' })).toBeVisible();
	await expect(nav.getByRole('button', { name: /actions for (Trash|Sent)/i })).toHaveCount(0);

	await page.request.post('/__mock/archive-mode', { data: { mode: 'move_all' } });
	await page.reload();
	await expect(nav.getByRole('link', { name: 'Foo' })).toBeVisible();
	await expect(nav.getByRole('button', { name: /^Folder actions for/ })).toHaveCount(0);
});

test('the desktop app offers neither Convert nor Delete folder while offline', async ({ page }) => {
	await asDesktop(page, { online: false });
	await inboxNs(page);
	await page.goto('/settings/labels');
	await expect(page.locator('[data-desktop="offline"]')).toBeVisible();
	await expect(rail(page).getByRole('link', { name: 'Foo' })).toBeVisible();
	await expect(rail(page).getByRole('button', { name: /^Folder actions for/ })).toHaveCount(0);
	await expect(templatesRow(page)).toContainText('2 messages');
	await expect(templatesRow(page).getByRole('button')).toHaveCount(0);
});
