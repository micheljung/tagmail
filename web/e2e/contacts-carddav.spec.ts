import type { Page } from '@playwright/test';
import type { AddressBookDto, ContactDto, OpDto } from '../../packages/api-types/src/index.ts';
import { expect, openInbox, signIn, test } from './helpers.ts';
import { XSS_INDEX, corpusOf, rowAt } from './mock/fixture.ts';
import {
	CARDDAV_HOST,
	ELSEWHERE_TITLE,
	WORK,
	type CarddavScenario,
	type ContactOutcome
} from './mock/contacts.ts';

test.use({ locale: 'en-US', timezoneId: 'Europe/Zurich', viewport: { width: 1280, height: 800 } });

interface Seen {
	contacts: ContactDto[];
	ops: OpDto[];
	books: AddressBookDto[];
	confirms: unknown[];
	bookPatches: Record<string, unknown>[];
}

const contactList = (page: Page) => page.getByRole('navigation', { name: 'Contact list' });
const toast = (page: Page, text: string | RegExp) =>
	page.locator('[data-toast]').filter({ hasText: text });

async function seen(page: Page): Promise<Seen> {
	return (await (await page.request.get('/__mock/contacts')).json()) as Seen;
}

async function scenario(page: Page, name: CarddavScenario) {
	await page.request.post('/__mock/carddav', { data: { scenario: name } });
}

async function nextOp(page: Page, outcome: ContactOutcome) {
	await page.request.post('/__mock/contact-ops', { data: { outcome } });
}

async function release(page: Page) {
	await page.request.post('/__mock/contact-ops', { data: { release: true } });
}

/** A plain one-message thread from `email`. */
function threadFrom(email: string): number {
	for (let i = 0; i < 500; i++) {
		const r = rowAt(i);
		if (i === XSS_INDEX || corpusOf(r.id) || r.messageCount !== 1) continue;
		if (r.senders[0]?.email === email) return r.id;
	}
	throw new Error(`fixture has no thread from ${email}`);
}

async function openContacts(page: Page, path = '/contacts') {
	await signIn(page);
	await page.goto(path);
}

test('without an address book the contacts page offers to connect one', async ({ page }) => {
	await signIn(page);
	await scenario(page, 'unconfigured');
	await page.goto('/contacts');
	await expect(page.getByRole('heading', { name: 'Connect an address book' })).toBeVisible();
	await expect(page.getByRole('searchbox', { name: 'Search contacts' })).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Import and export' })).toHaveCount(0);
	await expect(
		page
			.getByRole('navigation', { name: 'Address book' })
			.getByRole('link', { name: 'New contact' })
	).toHaveCount(0);

	await page.goto('/contacts/new');
	await expect(page).toHaveURL(/\/contacts$/);
	await expect(page.getByRole('form', { name: 'New contact' })).toHaveCount(0);
	await page
		.getByRole('main')
		.getByRole('link', { name: 'Connect an address book' })
		.first()
		.click();
	await expect(page).toHaveURL(/\/settings\/accounts\/1#carddav-title$/);
	const settings = page.getByRole('region', { name: 'Contacts' });
	await expect(settings.getByLabel('Contacts status')).toContainText('Not connected');

	await settings.getByRole('button', { name: 'Connect address book' }).click();
	const dialog = page.getByRole('dialog', { name: `Send your mail login to ${CARDDAV_HOST}?` });
	await expect(dialog).toContainText('sends your mail username and password');
	await dialog.getByRole('button', { name: 'Cancel' }).click();
	await expect(dialog).toBeHidden();
	expect((await seen(page)).confirms).toEqual([]);

	await settings.getByRole('button', { name: 'Connect address book' }).click();
	await dialog.getByRole('button', { name: `Send login to ${CARDDAV_HOST}` }).click();
	await expect(toast(page, 'Connected 1 address book')).toBeVisible();
	await expect(settings.getByLabel('Contacts status')).toContainText('Connected');
	const books = settings.getByRole('list', { name: 'Address books' });
	await expect(books.getByRole('listitem')).toHaveText([/Personal\s*4 contacts/]);
	await expect(settings.getByLabel('Default address book')).toHaveValue(
		'/dav/addressbooks/michel/personal/'
	);

	await page.goto('/contacts');
	await expect(contactList(page).getByRole('link')).toHaveCount(4);
});

test('without an address book mail and compose keep working', async ({ page }) => {
	await signIn(page);
	await scenario(page, 'unconfigured');
	await openInbox(page);
	await page.keyboard.press('c');
	const win = page.locator('section.window');
	const to = win.getByRole('combobox', { name: 'To recipients' });
	await to.pressSequentially('o');
	await expect(
		win
			.getByRole('listbox', { name: 'To suggestions' })
			.getByRole('option', { name: /Oskar Nyberg/ })
	).toContainText('Recent');
	await win.getByRole('option', { name: /Oskar Nyberg/ }).click();
	await expect(win.locator('.chip')).toHaveText([/Oskar Nyberg/]);
	await page.keyboard.press('Escape');

	await page.goto(`/thread/${threadFrom('kenji@watanabe.jp')}`);
	await expect(page.locator('.message.open .who strong')).toHaveText('Kenji Watanabe');
	await expect(page.getByRole('button', { name: 'Add to contacts' })).toHaveCount(0);
});

test('a new contact shows as saving until the server has it, then takes its id', async ({
	page
}) => {
	await openContacts(page);
	await nextOp(page, 'hold');
	await page.getByRole('link', { name: 'New contact' }).first().click();
	const form = page.getByRole('form', { name: 'New contact' });
	await expect(form.getByLabel('Address book')).toHaveCount(0);
	await form.getByLabel('First name', { exact: true }).fill('Ana');
	await form.getByLabel('Last name', { exact: true }).fill('Sousa');
	await form.getByRole('button', { name: 'Save' }).click();

	await expect(page).toHaveURL(/\/contacts\/-1$/);
	await expect(toast(page, 'Added Ana Sousa to contacts')).toBeVisible();
	const detail = page.getByRole('article', { name: 'Ana Sousa' });
	await expect(detail.getByRole('status')).toHaveText('Saving to Personal…');
	await expect(contactList(page).getByRole('link', { name: /Ana Sousa/ })).toContainText('Saving');
	expect((await seen(page)).contacts.map((c) => c.name)).not.toContain('Ana Sousa');

	// Edits made before it lands wait for it, then go to the landed copy.
	await detail.getByRole('button', { name: 'Edit' }).click();
	const edit = page.getByRole('form', { name: 'Edit contact' });
	await edit.getByLabel('Company').fill('Sousa & Filhos');
	await edit.getByRole('button', { name: 'Save' }).click();
	await expect(edit.getByRole('button', { name: 'Saving…' })).toBeVisible();

	await release(page);
	await expect(page).toHaveURL(/\/contacts\/5$/);
	await expect(toast(page, 'Saved Ana Sousa')).toBeVisible();
	await expect(detail).toContainText('Sousa & Filhos');
	await expect(detail.getByRole('status')).toHaveCount(0);
	await expect(contactList(page).getByRole('link', { name: /Ana Sousa/ })).toHaveCount(1);
	await expect(contactList(page).getByRole('link', { name: /Ana Sousa/ })).toHaveAttribute(
		'href',
		'/contacts/5'
	);
	await expect
		.poll(async () => (await seen(page)).contacts.find((c) => c.id === 5)?.org)
		.toBe('Sousa & Filhos');
});

test('an edit the server writes before answering does not stay saving', async ({ page }) => {
	await openContacts(page, '/contacts/2');
	const detail = page.getByRole('article', { name: 'Jonas Albrecht' });
	await expect(detail).toBeVisible();
	await nextOp(page, 'instant');
	await detail.getByRole('button', { name: 'Edit' }).click();
	await page.getByRole('form', { name: 'Edit contact' }).getByLabel('Job title').fill('Editor');
	await page.keyboard.press('Enter');
	await expect(detail).toContainText('Editor');
	await expect(detail.getByRole('status')).toHaveCount(0);
	await expect(contactList(page).getByRole('link', { name: /Jonas/ })).not.toContainText('Saving');
});

test('a failed save says so and is retried from the contact', async ({ page }) => {
	await openContacts(page, '/contacts/2');
	await nextOp(page, 'failed');
	const detail = page.getByRole('article', { name: 'Jonas Albrecht' });
	await detail.getByRole('button', { name: 'Favorite' }).click();
	const alert = detail.getByRole('alert');
	await expect(alert).toContainText("Your edit wasn't saved to your address book");
	await expect(alert).toContainText('503 Service Unavailable');
	await expect(
		contactList(page).getByRole('link', { name: /Jonas/ }).getByRole('img', { name: 'Not saved' })
	).toBeVisible();
	// The server's copy shows while the edit is not on the server.
	await expect(detail.getByRole('button', { name: 'Favorite' })).toHaveAttribute(
		'aria-pressed',
		'false'
	);

	await alert.getByRole('button', { name: 'Retry' }).click();
	await expect(detail.getByRole('alert')).toHaveCount(0);
	await expect(detail.getByRole('button', { name: 'Favorite' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await expect
		.poll(async () => (await seen(page)).contacts.find((c) => c.id === 2)?.favorite)
		.toBe(true);
});

test('a conflict offers to keep my edit or use the server version', async ({ page }) => {
	await openContacts(page, '/contacts/1');
	const detail = page.getByRole('article', { name: 'Maya Lindqvist' });

	async function conflictingEdit(company: string) {
		await nextOp(page, 'conflict');
		await detail.getByRole('button', { name: 'Edit' }).click();
		await page.getByRole('form', { name: 'Edit contact' }).getByLabel('Company').fill(company);
		await page.keyboard.press('Enter');
		const banner = detail.getByRole('alert');
		await expect(banner).toContainText('This contact was also changed somewhere else');
		await expect(detail).toContainText(ELSEWHERE_TITLE);
		await expect(detail).not.toContainText(company);
		return banner;
	}

	let banner = await conflictingEdit('Studio North');
	await banner.getByRole('button', { name: 'Use server version' }).click();
	await expect(detail.getByRole('alert')).toHaveCount(0);
	await expect(detail).toContainText('Lindqvist Studio');
	await expect(detail).toContainText(ELSEWHERE_TITLE);

	banner = await conflictingEdit('Studio South');
	await banner.getByRole('button', { name: 'Keep mine' }).click();
	await expect(detail.getByRole('alert')).toHaveCount(0);
	await expect(detail).toContainText('Studio South');
	await expect
		.poll(async () => (await seen(page)).contacts.find((c) => c.id === 1)?.org)
		.toBe('Studio South');
});

test('the unsynced panel names contact changes and explains a conflict', async ({ page }) => {
	await openContacts(page, '/contacts/3');
	await nextOp(page, 'conflict');
	await page
		.getByRole('article', { name: 'Priya Raman' })
		.getByRole('button', { name: 'Edit' })
		.click();
	await page.getByRole('form', { name: 'Edit contact' }).getByLabel('Company').fill('Raman Labs');
	await page.keyboard.press('Enter');
	await expect(page.getByRole('article', { name: 'Priya Raman' }).getByRole('alert')).toBeVisible();

	await openInbox(page);
	await page.getByRole('button', { name: /1 unsynced/ }).click();
	const item = page.getByRole('list', { name: 'Unsynced changes' }).getByRole('listitem');
	await expect(item).toContainText('Save changes to Priya Raman');
	await expect(item).toContainText("Changed elsewhere too — your edit wasn't saved");
	await item.getByRole('button', { name: 'Use server version' }).click();
	await expect(page.getByText('Everything is in sync')).toBeVisible();
});

test('address books can be hidden, are chosen for new contacts and may be read-only', async ({
	page
}) => {
	await signIn(page);
	await scenario(page, 'books');
	await page.goto('/contacts');
	const rail = page.getByRole('navigation', { name: 'Address book' });
	const books = rail.getByRole('list', { name: 'Address books' });
	await expect(books.getByRole('listitem')).toHaveText([
		/Personal\s*4/,
		/Work\s*1/,
		/Company directory\s*1/
	]);
	await expect(rail.getByRole('link', { name: /All contacts/ })).toContainText('6');

	await books.getByRole('checkbox', { name: 'Work' }).uncheck();
	await expect(contactList(page).getByRole('link', { name: /Noor Haddad/ })).toHaveCount(0);
	await expect(rail.getByRole('link', { name: /All contacts/ })).toContainText('5');
	expect((await seen(page)).bookPatches).toEqual([{ accountId: 1, href: WORK, visible: false }]);
	await page.reload();
	await expect(contactList(page).getByRole('link')).toHaveCount(5);
	await expect(books.getByRole('checkbox', { name: 'Work' })).not.toBeChecked();
	await books.getByRole('checkbox', { name: 'Work' }).check();
	await expect(contactList(page).getByRole('link', { name: /Noor Haddad/ })).toBeVisible();

	// Read-only books show their contacts but do not offer to change them.
	await contactList(page)
		.getByRole('link', { name: /Front Desk/ })
		.click();
	const desk = page.getByRole('article', { name: 'Front Desk' });
	await expect(desk).toContainText('Company directory · Read only');
	await expect(desk).toContainText('This address book is read-only on your server');
	for (const name of ['Edit', 'Favorite', 'Delete contact']) {
		await expect(desk.getByRole('button', { name, exact: true })).toBeDisabled();
	}

	await page.getByRole('link', { name: 'New contact' }).first().click();
	const form = page.getByRole('form', { name: 'New contact' });
	const target = form.getByLabel('Address book');
	await expect(target.getByRole('option')).toHaveText(['Personal', 'Work']);
	await expect(target).toHaveValue(/personal/);
	await target.selectOption({ label: 'Work' });
	await form.getByLabel('First name', { exact: true }).fill('Ines');
	await form.getByRole('button', { name: 'Save' }).click();
	const ines = page.getByRole('article', { name: 'Ines' });
	await expect(ines).toContainText('Work');
	await expect
		.poll(async () => (await seen(page)).contacts.find((c) => c.name === 'Ines')?.addressbookHref)
		.toBe(WORK);
});

test('a failing address book server is explained above the list', async ({ page }) => {
	await signIn(page);
	await scenario(page, 'failing');
	await page.goto('/contacts');
	const alert = page.getByRole('alert').filter({ hasText: "couldn't sync" });
	await expect(alert).toContainText(
		`Contacts couldn't sync with ${CARDDAV_HOST}: PROPFIND failed: 401 Unauthorized`
	);
	await expect(alert.getByRole('link', { name: 'Check settings' })).toHaveAttribute(
		'href',
		'/settings/accounts/1#carddav-title'
	);
	await expect(contactList(page).getByRole('link')).toHaveCount(4);
});

test('a server without address books says what to do', async ({ page }) => {
	await signIn(page);
	await scenario(page, 'no-books');
	await page.goto('/contacts');
	await expect(
		page.getByRole('heading', { name: 'No address book on your server yet' })
	).toBeVisible();
	await expect(
		page.getByRole('main').getByRole('link', { name: 'Contacts settings' })
	).toHaveAttribute('href', '/settings/accounts/1#carddav-title');
	await page.goto('/settings/accounts/1');
	await expect(page.getByRole('region', { name: 'Contacts' })).toContainText(
		'The server has no address book for this account yet'
	);
});

test('the host dialog names the address book login when one is set', async ({ page }) => {
	await signIn(page);
	await scenario(page, 'unconfigured');
	await page.goto('/settings/accounts/1');
	const settings = page.getByRole('region', { name: 'Contacts' });
	await settings.getByLabel('Login (if not your mail login)').fill('michel');
	await settings.getByLabel('Address book password').fill('secret');
	await settings.getByRole('button', { name: 'Connect address book' }).click();
	const dialog = page.getByRole('dialog', {
		name: `Send your address book login to ${CARDDAV_HOST}?`
	});
	await expect(dialog).toBeVisible();
	await dialog.getByRole('button', { name: 'Cancel' }).click();
});
