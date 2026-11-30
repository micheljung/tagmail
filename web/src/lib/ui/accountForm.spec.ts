import type { AccountDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import {
	addModeOf,
	emptyForm,
	formOf,
	needsPassword,
	oauthStartOf,
	patchOf,
	type AccountForm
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
	archiveMode: 'move_archive'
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
