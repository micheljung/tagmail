import type { AccountStatusDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import {
	RECONNECT_GRACE_MS,
	authBadgeLabel,
	authFailedText,
	authFixText,
	reasonText,
	problemShort,
	reconnectOutcome,
	syncBadgeLabel,
	syncFailingText,
	testAuthFailure,
	testStepText
} from './accountProblem';
import { phaseText } from './accountStatus';

const PASSWORD = { host: 'imap.example.com', oauth: false };
const GOOGLE = { host: 'imap.gmail.com', oauth: true };

function status(change: Partial<AccountStatusDto> = {}): AccountStatusDto {
	return {
		id: 1,
		name: 'Personal',
		email: null,
		status: 'active',
		phase: 'live',
		mailboxesTotal: 1,
		mailboxesLive: 1,
		textPending: 0,
		lastError: null,
		problem: null,
		problemReason: null,
		capabilities: [],
		degraded: [],
		...change
	};
}

const failed = (error: string) => ({ ok: false, error, ms: 12 });

describe('sign-in problem texts', () => {
	it('names the account in the badge', () => {
		expect(authBadgeLabel('Personal')).toBe('Personal: sign-in failed, fix');
	});

	it('names the server for password accounts and Google for OAuth ones', () => {
		expect(authFailedText(PASSWORD)).toBe(
			'imap.example.com rejected the sign-in. The password may have changed.'
		);
		expect(authFailedText(GOOGLE)).toBe('Google access was revoked or expired.');
		expect(authFixText(PASSWORD)).toMatch(/^Enter the current password/);
		expect(authFixText(GOOGLE)).toMatch(/^Reconnect Google/);
	});

	it('says Google sign-in is not set up when the server has no Google client', () => {
		const missing = { ...GOOGLE, googleMissing: true };
		expect(authFailedText(missing)).toBe('Google sign-in is not set up on this server.');
		expect(authFixText(missing)).toMatch(/^The server owner has to configure a Google client/);
		expect(authFailedText({ ...PASSWORD, googleMissing: true })).toBe(authFailedText(PASSWORD));
	});

	it('shows the reason only when there is one', () => {
		expect(reasonText('[AUTHENTICATIONFAILED] bad')).toBe('Details: [AUTHENTICATIONFAILED] bad');
		expect(reasonText('  ')).toBeNull();
		expect(reasonText(null)).toBeNull();
	});

	it('says "Sign-in failed" as the short status', () => {
		expect(phaseText(status({ problem: 'auth_failed', phase: 'pending' }), 'active')).toBe(
			'Sign-in failed'
		);
		expect(phaseText(status({ problem: 'auth_failed' }), 'disabled')).toBe('Disabled');
		expect(phaseText(status(), 'active')).toBe('Up to date');
	});
});

describe('sync problem texts', () => {
	it('names the account in the badge and keeps the short forms apart', () => {
		expect(syncBadgeLabel('Work')).toBe('Work: sync keeps failing, check');
		expect(problemShort('auth_failed')).toBe('Sign-in failed');
		expect(problemShort('sync_failing')).toBe('Sync keeps failing');
	});

	it('says the sign-in works but syncing does not', () => {
		expect(syncFailingText('imap.example.com')).toBe(
			'Signing in to imap.example.com works, but syncing has failed several times in a row.'
		);
		expect(phaseText(status({ problem: 'sync_failing', lastError: 'timed out' }), 'active')).toBe(
			'Sync keeps failing'
		);
	});
});

describe('account test steps', () => {
	it('recognises a rejected IMAP login and a revoked Google grant', () => {
		expect(testAuthFailure(failed('authentication failed: [AUTHENTICATIONFAILED] no'))).toEqual({
			reason: '[AUTHENTICATIONFAILED] no'
		});
		expect(testAuthFailure(failed('authentication failed'))).toEqual({ reason: null });
		const revoked = 'Google access revoked; reconnect the account (invalid_grant)';
		expect(testAuthFailure(failed(revoked))).toEqual({ reason: revoked });
	});

	it('leaves other failures and passing steps alone', () => {
		expect(testAuthFailure(failed('connect to imap.example.com:993: connection refused'))).toBe(
			null
		);
		expect(testAuthFailure({ ok: true, error: null, ms: 3 })).toBeNull();
	});

	it('reports a rejected login with the same words as the account page', () => {
		expect(testStepText(failed('authentication failed: bad password'), PASSWORD)).toEqual({
			text: authFailedText(PASSWORD),
			detail: 'Details: bad password'
		});
		expect(testStepText(failed('timed out'), PASSWORD)).toEqual({
			text: 'timed out',
			detail: null
		});
	});
});

describe('reconnectOutcome', () => {
	const saved = { savedAt: 1000, cleared: false };

	it('waits while the old failure may still be showing', () => {
		expect(reconnectOutcome(saved, status({ problem: 'auth_failed' }), 2000)).toBe('waiting');
		expect(reconnectOutcome(saved, undefined, 2000)).toBe('waiting');
		expect(reconnectOutcome(saved, status({ phase: 'pending' }), 2000)).toBe('waiting');
	});

	it('fails once the problem is back after it cleared, or after the grace time', () => {
		const back = status({ problem: 'auth_failed' });
		expect(reconnectOutcome({ ...saved, cleared: true }, back, 2000)).toBe('failed');
		expect(reconnectOutcome(saved, back, 1000 + RECONNECT_GRACE_MS)).toBe('failed');
	});

	it('is done once the account syncs or stops for another reason', () => {
		expect(reconnectOutcome(saved, status({ phase: 'initial' }), 2000)).toBe('done');
		expect(reconnectOutcome(saved, status({ phase: 'pending', lastError: 'refused' }), 2000)).toBe(
			'done'
		);
	});
});
