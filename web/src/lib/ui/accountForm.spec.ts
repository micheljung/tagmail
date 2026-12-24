import type { AccountDto, DiscoveredAccountDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import {
	addModeOf,
	discoverable,
	domainOf,
	emptyForm,
	foreignHosts,
	formOf,
	needsPassword,
	oauthStartOf,
	patchOf,
	serversOf,
	withDiscovered,
	withoutServers,
	type AccountForm,
	isGmailAddress
} from './accountForm';

const account: AccountDto = {
	id: 1,
	name: 'Personal',
	email: 'me@example.com',
	status: 'active',
	imapHost: 'imap.example.com',
	imapPort: 993,
	imapTls: 'tls',
	smtpHost: 'smtp.example.com',
	smtpPort: 465,
	smtpTls: 'tls',
	username: 'me@example.com',
	maxConnections: 4,
	authMethod: 'password',
	personalNamespace: null,
	archiveMode: 'move_archive',
	position: 1
};

const google: AccountDto = { ...account, authMethod: 'oauth_google' };

const edited = (change: Partial<AccountForm>) => ({ ...formOf(account), ...change });

describe('needsPassword', () => {
	it('is false for an untouched form and for harmless edits', () => {
		expect(needsPassword(formOf(account), account)).toBe(false);
		expect(needsPassword(edited({ name: 'Other', maxConnections: 2 }), account)).toBe(false);
	});

	it.each([
		{ imapHost: 'imap.evil.example' },
		{ imapPort: 143 },
		{ imapTls: 'starttls' },
		{ smtpHost: 'smtp.evil.example' },
		{ smtpPort: 587 },
		{ smtpTls: 'starttls' },
		{ username: 'other@example.com' }
	] satisfies Partial<AccountForm>[])('is true when %o changes', (change) => {
		expect(needsPassword(edited(change), account)).toBe(true);
	});

	it('ignores surrounding whitespace', () => {
		expect(needsPassword(edited({ imapHost: ' imap.example.com ' }), account)).toBe(false);
	});
});

describe('addModeOf', () => {
	it('offers Google first only when the server has it', () => {
		expect(addModeOf(true, null)).toBe('google');
		expect(addModeOf(true, 'google')).toBe('google');
		expect(addModeOf(false, null)).toBe('password');
		expect(addModeOf(false, 'google')).toBe('password');
	});

	it('keeps the password form when chosen', () => {
		expect(addModeOf(true, 'password')).toBe('password');
	});
});

describe('isGmailAddress', () => {
	it('matches only complete @gmail.com addresses', () => {
		expect(isGmailAddress(' Me@GMail.com ')).toBe(true);
		expect(isGmailAddress('me@googlemail.com')).toBe(true);
		for (const other of ['gmail.com', '@gmail.com', 'me@gmail.co', 'me@notgmail.com']) {
			expect(isGmailAddress(other)).toBe(false);
		}
	});
});

describe('oauthStartOf', () => {
	it('sends the trimmed email and only the optional fields that are filled', () => {
		const f = { ...emptyForm(), email: ' me@gmail.com ', name: ' ', displayName: ' Me ' };
		expect(oauthStartOf(f)).toEqual({ email: 'me@gmail.com', displayName: 'Me' });
		expect(oauthStartOf({ ...f, name: 'Work' })).toEqual({
			email: 'me@gmail.com',
			name: 'Work',
			displayName: 'Me'
		});
	});
});

describe('OAuth accounts', () => {
	it('never ask for or send a password', () => {
		const f = edited({ imapHost: 'imap.other.example', password: 'x', name: 'Renamed' });
		expect(needsPassword(f, google)).toBe(false);
		expect(patchOf(f, google)).toEqual({ name: 'Renamed', imapHost: 'imap.other.example' });
		expect(patchOf(f, account).password).toBe('x');
	});
});

describe('discovery', () => {
	const found: DiscoveredAccountDto = {
		imapHost: 'imap.example.com',
		imapPort: 993,
		imapTls: 'tls',
		smtpHost: 'smtp.example.com',
		smtpPort: 587,
		smtpTls: 'starttls',
		username: 'me',
		source: 'provider'
	};
	const untouched = serversOf(emptyForm());
	const typed = (change: Partial<AccountForm>) => ({ ...emptyForm(), ...change });

	it('asks only for a complete address while the servers are untouched', () => {
		expect(discoverable(typed({ email: ' me@example.com ' }), untouched)).toBe('me@example.com');
		for (const email of ['', 'me', 'me@', 'me@example', 'a b@example.com']) {
			expect(discoverable(typed({ email }), untouched), email).toBeNull();
		}
		const edited = typed({ email: 'me@example.com', imapHost: 'mail.example.com' });
		expect(discoverable(edited, untouched)).toBeNull();
		expect(discoverable(edited, serversOf(edited))).toBe('me@example.com');
	});

	it('fills the servers and the discovered username', () => {
		const email = 'me@example.com';
		const filled = withDiscovered(typed({ email, name: 'Work' }), found, email);
		expect(filled).toMatchObject({
			imapHost: found.imapHost,
			smtpPort: found.smtpPort,
			smtpTls: found.smtpTls,
			username: found.username,
			name: 'Work',
			email
		});
		expect(discoverable(filled, serversOf(filled))).toBe(email);
	});

	it('replaces a username that is the looked-up address', () => {
		const email = 'me@example.com';
		// Typing the address into the username field is the normal flow.
		const f = withDiscovered(typed({ email, username: ' me@example.com ' }), found, email);
		expect(f.username).toBe('me');
		expect(f.smtpPort).toBe(587);
	});

	it('replaces the username discovery filled earlier', () => {
		const email = 'me@other.example';
		const earlier = typed({ email, username: 'me@example.com' });
		const f = withDiscovered(earlier, { ...found, username: 'me@other' }, email, 'me@example.com');
		expect(f.username).toBe('me@other');
	});

	it('keeps a different username the owner typed', () => {
		const email = 'me@example.com';
		const own = typed({ email, username: 'jane.login' });
		expect(withDiscovered(own, found, email).username).toBe('jane.login');
		expect(withDiscovered(own, found, email, 'me').username).toBe('jane.login');
	});

	it('resets only the server fields', () => {
		const f = withDiscovered(typed({ email: 'me@example.com', name: 'Work' }), found, 'x@y.z');
		const cleared = withoutServers(f);
		expect(serversOf(cleared)).toBe(serversOf(emptyForm()));
		expect(cleared).toMatchObject({ name: 'Work', email: 'me@example.com', username: 'me' });
	});

	it('names hosts outside the address domain', () => {
		expect(foreignHosts(found, 'example.com')).toEqual([]);
		expect(foreignHosts(found, 'Example.COM')).toEqual([]);
		expect(foreignHosts({ ...found, imapHost: 'example.com' }, 'example.com')).toEqual([]);
		expect(foreignHosts(found, 'mail.example.com')).toEqual([
			'imap.example.com',
			'smtp.example.com'
		]);
		expect(foreignHosts({ ...found, smtpHost: 'smtp.evilexample.com' }, 'example.com')).toEqual([
			'smtp.evilexample.com'
		]);
		const idn = {
			...found,
			imapHost: 'imap.xn--bcher-kva.example',
			smtpHost: 'xn--bcher-kva.example'
		};
		expect(foreignHosts(idn, 'bücher.example')).toEqual([]);
	});

	it('names the domain of an address', () => {
		expect(domainOf(' Me@Mail.Example.COM ')).toBe('mail.example.com');
		expect(domainOf('a@b@example.com')).toBe('example.com');
	});
});
