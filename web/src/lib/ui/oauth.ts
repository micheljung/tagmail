import { ApiError } from '../transport';
import { errorText } from './errors';

export type CallbackParams =
	| { kind: 'finish'; code: string; state: string }
	| { kind: 'denied'; error: string }
	| { kind: 'invalid' };

/** What Google's redirect carried; an `error` parameter wins and must never reach the server. */
export function parseCallback(query: URLSearchParams): CallbackParams {
	const error = query.get('error');
	if (error) return { kind: 'denied', error };
	const code = query.get('code');
	const state = query.get('state');
	return code && state ? { kind: 'finish', code, state } : { kind: 'invalid' };
}

const MESSAGES: Record<string, string> = {
	oauth_state_invalid: 'This sign-in link expired or was already used. Start again.',
	oauth_denied: 'Google sign-in was cancelled or refused. Start again to try once more.',
	oauth_no_refresh_token:
		'Google did not grant lasting access. Remove Tagmail at myaccount.google.com/permissions, then start again.',
	oauth_token_failed: 'Google could not be reached to finish signing in. Try again in a moment.',
	oauth_unavailable: 'Google sign-in is not set up on this server.'
};

const HTTP_UNAUTHORIZED = 401;

export function callbackErrorText(p: CallbackParams): string {
	if (p.kind === 'denied') {
		return p.error === 'access_denied'
			? MESSAGES.oauth_denied
			: 'Google refused the sign-in. Start again to try once more.';
	}
	return 'This page is only reached from Google sign-in. Start again from the account settings.';
}

/** User-facing text for a failed start or finish call. */
export function oauthErrorText(e: unknown): string {
	if (e instanceof ApiError) {
		if (e.status === HTTP_UNAUTHORIZED)
			return 'Sign in to Tagmail first, then connect Google again.';
		// The server's own message says which check failed (account_test_failed).
		return MESSAGES[e.code] ?? errorText(e);
	}
	return errorText(e);
}
