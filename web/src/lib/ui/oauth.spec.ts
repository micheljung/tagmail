import { describe, expect, it } from 'vitest';
import { ApiError } from '../transport';
import { callbackErrorText, oauthErrorText, parseCallback } from './oauth';

const q = (s: string) => new URLSearchParams(s);

describe('parseCallback', () => {
	it('reads code and state', () => {
		expect(parseCallback(q('code=4%2Fabc&state=xyz&scope=mail'))).toEqual({
			kind: 'finish',
			code: '4/abc',
			state: 'xyz'
		});
	});

	it('never finishes when Google sent an error, even with a code', () => {
		expect(parseCallback(q('error=access_denied&code=c&state=s'))).toEqual({
			kind: 'denied',
			error: 'access_denied'
		});
	});

	it.each(['', 'code=c', 'state=s', 'code=&state=s'])('rejects %j', (s) => {
		expect(parseCallback(q(s))).toEqual({ kind: 'invalid' });
	});
});

describe('callbackErrorText', () => {
	it('explains a refusal and other errors', () => {
		expect(callbackErrorText({ kind: 'denied', error: 'access_denied' })).toMatch(/cancelled/);
		expect(callbackErrorText({ kind: 'denied', error: 'server_error' })).toBe(
			'Google refused the sign-in. Start again to try once more.'
		);
		expect(callbackErrorText({ kind: 'invalid' })).toMatch(/Start again/);
	});
});

describe('oauthErrorText', () => {
	const err = (status: number, code: string, message = 'server words') =>
		new ApiError(status, { error: code, message });

	it.each([
		['oauth_state_invalid', 400, /expired/],
		['oauth_denied', 400, /cancelled/],
		['oauth_no_refresh_token', 400, /permissions/],
		['oauth_token_failed', 502, /could not be reached/],
		['oauth_unavailable', 409, /not set up/]
	])('maps %s', (code, status, text) => {
		expect(oauthErrorText(err(status, code))).toMatch(text);
	});

	it('passes the server message for a failed connection test', () => {
		expect(oauthErrorText(err(422, 'account_test_failed', 'IMAP refused the token'))).toBe(
			'IMAP refused the token'
		);
	});

	it('maps rate limits and a missing login', () => {
		expect(oauthErrorText(err(429, 'rate_limited'))).toMatch(/Too many/);
		expect(oauthErrorText(err(401, 'unauthorized'))).toMatch(/Sign in to Tagmail/);
	});
});
