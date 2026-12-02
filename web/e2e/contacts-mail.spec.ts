import type { Page } from '@playwright/test';
import type { ContactDto } from '../../packages/api-types/src/index.ts';
import { expect, openInbox, signIn, test } from './helpers.ts';
import { invitationThread } from './mock/calendar.ts';
import { NOW, XSS_INDEX, corpusOf, rowAt } from './mock/fixture.ts';

test.use({ locale: 'en-US', timezoneId: 'Europe/Zurich', viewport: { width: 1280, height: 800 } });

const toast = (page: Page, text: string | RegExp) =>
	page.locator('[data-toast]').filter({ hasText: text });

async function stored(page: Page): Promise<ContactDto[]> {
	return ((await (await page.request.get('/__mock/contacts')).json()) as { contacts: ContactDto[] })
		.contacts;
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

test('the recipient field suggests contacts and recent correspondents', async ({ page }) => {
	await openInbox(page);
	await page.keyboard.press('c');
	const win = page.locator('section.window');
	const to = win.getByRole('combobox', { name: 'To recipients' });
	await expect(to).toBeFocused();
	await to.pressSequentially('pri');
	const list = win.getByRole('listbox', { name: 'To suggestions' });
	await expect(list.getByRole('option')).toHaveText([/Priya Raman\s*priya@ramanlabs.dev/]);
	await expect(to).toHaveAttribute('aria-expanded', 'true');
	await expect(list.getByRole('option').first()).toHaveAttribute('aria-selected', 'true');
	await expect(to).toHaveAttribute('aria-activedescendant', /.+/);
	await to.press('Enter');
	await expect(win.locator('.chip')).toHaveText([/Priya Raman/]);
	await expect(to).toHaveValue('');
	await expect(list).toHaveCount(0);

	// A recent correspondent, not a contact, chosen with the arrow keys.
	await to.pressSequentially('o');
	await expect(list.getByRole('option', { name: /Oskar Nyberg/ })).toContainText('Recent');
	const options = list.getByRole('option');
	const oskar = (await options.allInnerTexts()).findIndex((t) => t.includes('Oskar Nyberg'));
	for (let i = 0; i < oskar; i++) await to.press('ArrowDown');
	await expect(options.nth(oskar)).toHaveAttribute('aria-selected', 'true');
	await to.press('Tab');
	await expect(win.locator('.chip')).toHaveText([/Priya Raman/, /Oskar Nyberg/]);

	// Escape closes the suggestions, not the compose window; a new address goes in as typed.
	await to.focus();
	await to.pressSequentially('elif');
	await expect(list).toBeVisible();
	await to.press('Escape');
	await expect(list).toHaveCount(0);
	await expect(win).toBeVisible();
	await to.fill('');
	await to.pressSequentially('maya.new@example.org');
	await to.press('Enter');
	await expect(win.locator('.chip')).toHaveText([
		/Priya Raman/,
		/Oskar Nyberg/,
		/maya.new@example.org/
	]);

	// Pasted lists still split into chips.
	await win.getByRole('button', { name: 'Cc', exact: true }).click();
	const cc = win.getByRole('combobox', { name: 'Cc recipients' });
	await cc.focus();
	await page.evaluate(() => {
		const data = new DataTransfer();
		data.setData('text/plain', 'a@b.example, Elif <elif.demir@kayak-club.org>');
		document.activeElement!.dispatchEvent(
			new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true })
		);
	});
	await expect(win.locator('.chip')).toHaveCount(5);
});

test('a sender is added to contacts in one click and then opens there', async ({ page }) => {
	await signIn(page);
	await page.goto(`/thread/${threadFrom('kenji@watanabe.jp')}`);
	const add = page.getByRole('button', { name: 'Add to contacts' });
	await add.click();
	await expect(toast(page, 'Added Kenji Watanabe to contacts')).toBeVisible();
	// It shows as a contact at once, while the server still writes it.
	const view = page.getByRole('link', { name: 'View contact' });
	await expect(view).toBeVisible();
	await expect
		.poll(async () => (await stored(page)).find((c) => c.name === 'Kenji Watanabe'))
		.toMatchObject({
			given: 'Kenji',
			family: 'Watanabe',
			emails: [{ value: 'kenji@watanabe.jp' }]
		});
	await view.click();
	await expect(page.getByRole('heading', { name: 'Kenji Watanabe', level: 1 })).toBeVisible();
	await expect(page).toHaveURL(/\/contacts\/5$/);
});

test('mail shows contact names for known addresses', async ({ page }) => {
	await signIn(page);
	await page.request.patch('/api/contacts/1', {
		data: { displayName: 'Maya (Studio)' },
		headers: { 'X-Requested-With': 'tagmail' }
	});
	await openInbox(page);
	await expect(page.locator('.who', { hasText: 'Maya (Studio)' }).first()).toBeVisible();
	await page.goto(`/thread/${threadFrom('maya@lindqvist.studio')}`);
	await expect(page.locator('.message.open .who strong')).toHaveText('Maya (Studio)');
	await expect(page.getByRole('link', { name: 'View contact' })).toHaveAttribute(
		'href',
		'/contacts/1'
	);
	// Live: a rename elsewhere reaches the open conversation through the change feed.
	await page.request.patch('/api/contacts/1', {
		data: { displayName: 'Maya L.' },
		headers: { 'X-Requested-With': 'tagmail' }
	});
	await expect(page.locator('.message.open .who strong')).toHaveText('Maya L.');
});

test('guest suggestions in the event editor and the invitation organizer', async ({ page }) => {
	await page.clock.setFixedTime(new Date(NOW * 1000));
	await signIn(page);
	await page.request.post('/__mock/caldav', { data: { scenario: 'configured' } });
	await page.goto('/calendar?view=week&date=2026-11-25');
	await page.getByRole('button', { name: 'New event' }).click();
	const dialog = page.getByRole('dialog', { name: /event/ });
	await dialog.getByLabel('Title').fill('Studio visit');
	const guest = dialog.getByRole('combobox', { name: 'Add guest' });
	await guest.pressSequentially('may');
	const list = dialog.getByRole('listbox', { name: 'Guest suggestions' });
	await expect(list.getByRole('option')).toHaveText([/Maya Lindqvist/]);
	await guest.press('Escape');
	await expect(list).toHaveCount(0);
	await expect(dialog).toBeVisible();
	await guest.pressSequentially('a');
	await list.getByRole('option', { name: /Maya Lindqvist/ }).click();
	await expect(dialog.locator('.list li')).toHaveText([/Maya Lindqvist\s*<maya@lindqvist.studio>/]);
	await expect(guest).toHaveValue('');
	await expect(guest).toBeFocused();

	await page.keyboard.press('Escape');
	await page.goto(`/thread/${invitationThread('request')}`);
	const card = page.getByRole('region', { name: 'Calendar invitation' });
	await card.getByRole('button', { name: 'Add to contacts' }).click();
	await expect(toast(page, 'Added Dana Keller to contacts')).toBeVisible();
	await expect(card.getByRole('link', { name: 'View contact' })).toBeVisible();
});
