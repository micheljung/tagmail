import type { Page } from '@playwright/test';
import type { ContactDto } from '../../packages/api-types/src/index.ts';
import { expect, openInbox, signIn, test } from './helpers.ts';
import { NOW } from './mock/fixture.ts';

test.use({ locale: 'en-US', timezoneId: 'Europe/Zurich', viewport: { width: 1280, height: 800 } });

const contactList = (page: Page) => page.getByRole('navigation', { name: 'Contact list' });
const toast = (page: Page, text: string | RegExp) =>
	page.locator('[data-toast]').filter({ hasText: text });

async function stored(page: Page): Promise<{ contacts: ContactDto[]; imports: string[] }> {
	return (await (await page.request.get('/__mock/contacts')).json()) as {
		contacts: ContactDto[];
		imports: string[];
	};
}

async function openContacts(page: Page, path = '/contacts') {
	await signIn(page);
	await page.goto(path);
	await expect(contactList(page)).toBeVisible();
}

test('g then c opens the address book with favorites first and letter headings', async ({
	page
}) => {
	await openInbox(page);
	await page.keyboard.press('g');
	await page.keyboard.press('c');
	await expect(page).toHaveURL(/\/contacts$/);
	const rail = page.getByRole('navigation', { name: 'Address book' });
	await expect(rail.getByRole('link', { name: 'Contacts', exact: true })).toHaveAttribute(
		'aria-current',
		'true'
	);
	await expect(rail.getByRole('link', { name: /All contacts/ })).toContainText('4');
	const headings = contactList(page).getByRole('heading');
	await expect(headings).toHaveText(['Favorites', 'E', 'J', 'P']);
	await expect(
		contactList(page).getByRole('region', { name: 'Favorites' }).getByRole('link')
	).toHaveText([/Maya Lindqvist/]);

	await page.keyboard.press('/');
	const search = page.getByRole('searchbox', { name: 'Search contacts' });
	await expect(search).toBeFocused();
	await page.keyboard.type('field');
	await expect(contactList(page).getByRole('link')).toHaveText([/Jonas Albrecht/]);
	await page.keyboard.press('ArrowDown');
	await expect(contactList(page).getByRole('link', { name: /Jonas/ })).toBeFocused();
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(/\/contacts\/2$/);
	await expect(page.getByRole('heading', { name: 'Jonas Albrecht', level: 1 })).toBeVisible();
	await expect(page.getByText('Fieldnotes', { exact: true })).toBeVisible();

	await search.fill('nobody');
	await expect(contactList(page)).toContainText('No contacts match “nobody”');
	await search.press('Escape');
	await expect(search).toHaveValue('');
	await search.blur();
	await page.keyboard.press('j');
	await expect(page).toHaveURL(/\/contacts\/3$/);
	await page.keyboard.press('k');
	await expect(page).toHaveURL(/\/contacts\/2$/);
	await page.keyboard.press('u');
	await expect(page).toHaveURL(/\/contacts$/);
});

test('a contact is created, edited, starred, deleted and brought back', async ({ page }) => {
	await openContacts(page);
	await page.getByRole('link', { name: 'New contact' }).first().click();
	const form = page.getByRole('form', { name: 'New contact' });
	await expect(form.getByLabel('First name', { exact: true })).toBeFocused();
	await form.getByRole('button', { name: 'Save' }).click();
	await expect(form.getByRole('alert')).toHaveText('Add a name, a company or an email address.');
	await form.getByLabel('First name', { exact: true }).fill('Kenji');
	await form.getByLabel('Last name', { exact: true }).fill('Watanabe');
	await form.getByRole('button', { name: 'Add email' }).click();
	await expect(form.getByLabel('Email 1', { exact: true })).toBeFocused();
	await page.keyboard.type('kenji@watanabe');
	await form.getByRole('button', { name: 'Save' }).click();
	await expect(form.getByRole('alert')).toContainText('“kenji@watanabe” is not a valid email');
	await expect(form.getByLabel('Email 1', { exact: true })).toBeFocused();
	await page.keyboard.type('.jp');
	await form.getByLabel('Label of email 1', { exact: true }).fill('work');
	await form.getByLabel('Birthday day').fill('29');
	await form.getByLabel('Birthday month').selectOption({ label: 'February' });
	await form.getByRole('button', { name: 'Save' }).click();

	await expect(page).toHaveURL(/\/contacts\/5$/);
	await expect(toast(page, 'Added Kenji Watanabe to contacts')).toBeVisible();
	const detail = page.getByRole('article', { name: 'Kenji Watanabe' });
	await expect(detail).toContainText('kenji@watanabe.jp');
	await expect(detail).toContainText('February 29');
	await expect(contactList(page).getByRole('link', { name: /Kenji Watanabe/ })).toHaveAttribute(
		'aria-current',
		'page'
	);

	await detail.getByRole('button', { name: 'Edit' }).click();
	await expect(page).toHaveURL(/\/contacts\/5\?edit=1$/);
	const edit = page.getByRole('form', { name: 'Edit contact' });
	await edit.getByLabel('Company').fill('Watanabe Design');
	await edit.getByRole('button', { name: 'Add phone' }).click();
	await page.keyboard.type('+81 3 1234 5678');
	await page.keyboard.press('Enter');
	await expect(toast(page, 'Saved Kenji Watanabe')).toBeVisible();
	await expect(page).toHaveURL(/\/contacts\/5$/);
	await expect(detail).toContainText('Watanabe Design');
	await expect(detail.getByRole('link', { name: 'Call' })).toHaveAttribute(
		'href',
		'tel:+81312345678'
	);
	// The server writes it to the address book a moment later.
	await expect
		.poll(async () => (await stored(page)).contacts.find((c) => c.id === 5))
		.toMatchObject({
			org: 'Watanabe Design',
			birthday: '--02-29',
			emails: [{ value: 'kenji@watanabe.jp', label: 'work' }],
			phones: [{ value: '+81 3 1234 5678', label: null }]
		});

	await detail.getByRole('button', { name: 'Edit' }).click();
	await page.getByRole('form', { name: 'Edit contact' }).getByLabel('Company').fill('Changed');
	await page.keyboard.press('Escape');
	await expect(detail).toContainText('Watanabe Design');

	const star = detail.getByRole('button', { name: 'Favorite' });
	await star.click();
	await expect(star).toHaveAttribute('aria-pressed', 'true');
	await expect(
		contactList(page).getByRole('region', { name: 'Favorites' }).getByRole('link')
	).toHaveCount(2);

	await detail.getByRole('button', { name: 'Delete contact' }).click();
	await expect(page).toHaveURL(/\/contacts$/);
	await expect(contactList(page).getByRole('link', { name: /Kenji/ })).toHaveCount(0);
	await toast(page, 'Deleted Kenji Watanabe').getByRole('button', { name: 'Undo' }).click();
	await expect(toast(page, 'Restored Kenji Watanabe')).toBeVisible();
	await expect(page.getByRole('article', { name: 'Kenji Watanabe' })).toContainText(
		'Watanabe Design'
	);
	await expect(page).toHaveURL(/\/contacts\/5$/);
	// The delete waited for the undo time, so the contact never left the server.
	await expect
		.poll(async () => (await stored(page)).contacts.find((c) => c.id === 5))
		.toMatchObject({ uid: 'mock-contact-5', favorite: true });
});

test('a contact shows recent conversations and upcoming events with them', async ({ page }) => {
	await page.clock.setFixedTime(new Date(NOW * 1000));
	await signIn(page);
	await page.request.post('/__mock/caldav', { data: { scenario: 'configured' } });
	await page.request.post('/api/contacts', {
		data: { displayName: 'The Boss', emails: [{ value: 'boss@example.com' }] },
		headers: { 'X-Requested-With': 'tagmail' }
	});
	// The create is queued; wait until the server holds it under its id.
	await expect
		.poll(async () => (await stored(page)).contacts.find((c) => c.id === 5)?.name)
		.toBe('The Boss');
	await page.goto('/contacts/5');
	const events = page.getByRole('region', { name: 'Upcoming events' });
	await expect(events.getByRole('link')).toHaveText([/Workshop/]);
	await expect(events.getByRole('link')).toHaveAttribute(
		'href',
		'/calendar?view=day&date=2026-12-04'
	);

	await page.goto('/contacts/1');
	const recent = page.getByRole('region', { name: 'Recent conversations' });
	const threads = recent.getByRole('listitem');
	await expect(threads.first()).toBeVisible();
	expect(await threads.count()).toBeLessThanOrEqual(5);
	await expect(recent.getByRole('link', { name: 'See all' })).toHaveAttribute(
		'href',
		`/search?q=${encodeURIComponent('from:maya@lindqvist.studio OR to:maya@lindqvist.studio')}`
	);
	await threads.first().getByRole('link').click();
	await expect(page).toHaveURL(/\/thread\/\d+$/);
});

test('vCards import into the address book and export from it', async ({ page }) => {
	await openContacts(page);
	const vcf = [
		'BEGIN:VCARD',
		'VERSION:3.0',
		'FN:Ana Sousa',
		'N:Sousa;Ana;;;',
		'EMAIL;TYPE=home:ana@sousa.family',
		'END:VCARD',
		'BEGIN:VCARD',
		'VERSION:3.0',
		'FN:Priya Raman',
		'ORG:Raman Labs',
		'EMAIL:priya@ramanlabs.dev',
		'END:VCARD',
		'BEGIN:VCARD',
		'VERSION:3.0',
		'NOTE:no name and no email',
		'END:VCARD'
	].join('\r\n');
	const menu = page.getByRole('button', { name: 'Import and export' });
	await menu.click();
	await expect(page.getByRole('menuitem', { name: 'Import from vCard…' })).toBeFocused();
	await page.keyboard.press('ArrowDown');
	await expect(page.getByRole('menuitem', { name: 'Export all as vCard' })).toBeFocused();
	await page.keyboard.press('Escape');
	await expect(menu).toBeFocused();
	await page.getByLabel('vCard file to import').setInputFiles({
		name: 'friends.vcf',
		mimeType: 'text/vcard',
		buffer: Buffer.from(vcf)
	});
	await expect(
		toast(page, 'Imported contacts: 1 new, 1 updated, 1 skipped — saving 2 to Personal')
	).toBeVisible();
	await expect(contactList(page).getByRole('link', { name: /Ana Sousa/ })).toBeVisible();
	await contactList(page)
		.getByRole('link', { name: /Priya Raman/ })
		.click();
	await expect(page.getByRole('article', { name: 'Priya Raman' })).toContainText('Raman Labs');

	await menu.click();
	const download = page.waitForEvent('download');
	await page.getByRole('menuitem', { name: 'Export all as vCard' }).click();
	const file = await download;
	expect(file.suggestedFilename()).toBe('tagmail-contacts.vcf');
	const text = (await (await file.createReadStream()).toArray()).join('');
	expect(text).toContain('FN:Ana Sousa');
	expect(text.match(/BEGIN:VCARD/g)).toHaveLength(5);
});

test('an empty address book invites to add or import', async ({ page }) => {
	await page.request.post('/__mock/contacts', { data: { empty: true } });
	await signIn(page);
	await page.goto('/contacts');
	await expect(page.getByRole('heading', { name: 'Your address book is empty' })).toBeVisible();
	await expect(page.getByRole('button', { name: 'Import vCard…' })).toBeVisible();
	await page.getByRole('main').getByRole('link', { name: 'New contact' }).click();
	await expect(page.getByRole('form', { name: 'New contact' })).toBeVisible();
	await page.getByRole('button', { name: 'Cancel' }).click();
	await expect(page).toHaveURL(/\/contacts$/);
});
