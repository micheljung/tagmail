import type { AccountProblem, AccountStatusDto, TestStepDto } from '@tagmail/api-types';

/** Whom the account signs in to: a mail server with a password, or Google. */
export interface SignIn {
	host: string;
	oauth: boolean;
	/** The server has no Google client, so Google access cannot be granted again. */
	googleMissing?: boolean;
}

/** A saved password waits this long for the restarted login before an old failure counts again. */
export const RECONNECT_GRACE_MS = 10_000;

/** The accessible name of the nav's warning link. */
export function authBadgeLabel(name: string): string {
	return `${name}: sign-in failed, fix`;
}

/** The accessible name of the nav's warning link when syncing keeps failing. */
export function syncBadgeLabel(name: string): string {
	return `${name}: sync keeps failing, check`;
}

/** The nav's and the list's short form of a problem. */
export function problemShort(problem: AccountProblem): string {
	return problem === 'auth_failed' ? 'Sign-in failed' : 'Sync keeps failing';
}

/** Why mail stopped arriving although the sign-in works. */
export function syncFailingText(host: string): string {
	return `Signing in to ${host} works, but syncing has failed several times in a row.`;
}

/** What to do about a sync that keeps failing. */
export const SYNC_FIX_TEXT =
	'Mail syncs again by itself once an attempt succeeds. If it keeps failing, restart the server and check its log.';

/** Why the account stopped syncing, in plain words. */
export function authFailedText(to: SignIn): string {
	if (to.oauth && to.googleMissing) return 'Google sign-in is not set up on this server.';
	return to.oauth
		? 'Google access was revoked or expired.'
		: `${to.host} rejected the sign-in. The password may have changed.`;
}

/** The one thing that fixes it. */
export function authFixText(to: SignIn): string {
	if (to.oauth && to.googleMissing) {
		return 'The server owner has to configure a Google client before this account can sign in again.';
	}
	return to.oauth
		? 'Reconnect Google and allow access again; mail syncs again right after.'
		: 'Enter the current password below and save; mail syncs again right after.';
}

/** The server's own words, shown under the cause. */
export function reasonText(reason: string | null | undefined): string | null {
	const text = reason?.trim();
	return text ? `Details: ${text}` : null;
}

const IMAP_AUTH = /^authentication failed(?::\s*(.*))?$/is;
const GOOGLE_REVOKED = /^Google access revoked\b/;

/**
 * A failed test step that is a rejected sign-in, with the server's reason;
 * `null` for other failures (unreachable host, TLS, timeouts).
 */
export function testAuthFailure(step: TestStepDto): { reason: string | null } | null {
	if (step.ok || !step.error) return null;
	const imap = IMAP_AUTH.exec(step.error.trim());
	if (imap) return { reason: imap[1]?.trim() || null };
	if (GOOGLE_REVOKED.test(step.error)) return { reason: step.error };
	return null;
}

/** A failed test step in the words the account page uses for the same failure. */
export function testStepText(
	step: TestStepDto,
	to: SignIn
): { text: string; detail: string | null } {
	const auth = testAuthFailure(step);
	if (auth) return { text: authFailedText(to), detail: reasonText(auth.reason) };
	return { text: step.error ?? 'Failed', detail: null };
}

/** After a corrected password is saved, until the restarted login answers. */
export interface Reconnect {
	savedAt: number;
	/** The status showed the account without the problem since the save. */
	cleared: boolean;
}

/**
 * What the polled status says about a reconnect: still `waiting`, `failed`
 * again, or `done` (signed in, or stopped for an unrelated reason). The
 * first status after a save can still be the old run's; a failure counts
 * once the problem was gone in between, or after `RECONNECT_GRACE_MS`.
 */
export function reconnectOutcome(
	r: Reconnect,
	s: AccountStatusDto | undefined,
	now: number
): 'waiting' | 'failed' | 'done' {
	if (!s) return 'waiting';
	if (s.problem === 'auth_failed') {
		return r.cleared || now - r.savedAt >= RECONNECT_GRACE_MS ? 'failed' : 'waiting';
	}
	return s.phase === 'pending' && !s.lastError ? 'waiting' : 'done';
}
