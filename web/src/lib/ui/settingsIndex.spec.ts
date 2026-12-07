import { describe, expect, it } from 'vitest';
import { scopeOf } from './headerSearch.svelte.ts';
import { matchSettings, settingsIndex } from './settingsIndex.ts';

const web = settingsIndex({ desktop: false, accounts: [{ id: 3, name: 'Personal' }] });

describe('settingsIndex', () => {
	it('lists the web pages, or the desktop page in the app', () => {
		const hrefs = (desktop: boolean) =>
			settingsIndex({ desktop, accounts: [] }).map((e) => e.href.split('#')[0]);
		expect(hrefs(false)).toContain('/settings/devices');
		expect(hrefs(false)).not.toContain('/settings/desktop');
		expect(hrefs(true)).toContain('/settings/desktop');
		expect(hrefs(true)).not.toContain('/settings/notifications');
	});

	it('lists account sections under the account', () => {
		expect(web).toContainEqual(
			expect.objectContaining({
				title: 'Send mail as',
				page: 'Personal',
				href: '/settings/accounts/3#identities-title'
			})
		);
	});
});

describe('matchSettings', () => {
	it('needs every word, accents and case aside', () => {
		expect(matchSettings(web, 'SIGNATURE').map((e) => e.title)).toEqual(['Send mail as']);
		expect(matchSettings(web, 'personal caldav').map((e) => e.title)).toEqual(['Calendar']);
		expect(matchSettings(web, 'passkeys sessions').map((e) => e.title)).toEqual(['Passkeys']);
		expect(matchSettings(web, 'passkeys labels')).toEqual([]);
	});

	it('puts titles starting with the first word first', () => {
		const titles = matchSettings(web, 'label').map((e) => e.title);
		expect(titles[0]).toBe('Labels & folders');
		expect(titles).toContain('Your labels');
	});

	it('finds nothing for an empty query', () => {
		expect(matchSettings(web, '  ')).toEqual([]);
	});
});

describe('scopeOf', () => {
	it('maps each section to its search', () => {
		expect(scopeOf('/inbox')).toBe('mail');
		expect(scopeOf('/thread/4')).toBe('mail');
		expect(scopeOf('/search')).toBe('mail');
		expect(scopeOf('/contacts/2')).toBe('contacts');
		expect(scopeOf('/calendar')).toBe('calendar');
		expect(scopeOf('/settings/labels')).toBe('settings');
		expect(scopeOf('/settingsx')).toBe('mail');
	});
});
