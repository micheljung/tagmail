import type { MailtoDto } from '@tagmail/api-types';

/** Percent-decoding that never fails: bad UTF-8 becomes U+FFFD, a stray `%` stays. */
function decode(s: string): string {
	const bytes: number[] = [];
	const encoder = new TextEncoder();
	for (let i = 0; i < s.length;) {
		const hex = s[i] === '%' ? s.slice(i + 1, i + 3) : '';
		if (/^[0-9a-fA-F]{2}$/.test(hex)) {
			bytes.push(parseInt(hex, 16));
			i += 3;
		} else {
			const point = s.codePointAt(i)!;
			bytes.push(...encoder.encode(String.fromCodePoint(point)));
			i += point > 0xffff ? 2 : 1;
		}
	}
	return new TextDecoder().decode(new Uint8Array(bytes));
}

function addresses(list: string): string[] {
	return list
		.split(',')
		.map((a) => decode(a).trim())
		.filter((a) => a !== '');
}

function splitOnce(s: string, sep: string): [string, string | undefined] {
	const i = s.indexOf(sep);
	return i < 0 ? [s, undefined] : [s.slice(0, i), s.slice(i + 1)];
}

/**
 * Mirrors `parse_mailto` in `desktop/src-tauri/src/mailto.rs`. `to`
 * addresses come from the path and every `to` hfield; `cc`, `bcc`,
 * `subject` and `body` are kept, every other hfield (e.g. `attach`) is
 * dropped. `+` is a literal plus, as RFC 6068 says.
 */
export function parseMailto(uri: string): MailtoDto | null {
	const [scheme, rest] = splitOnce(uri, ':');
	if (rest === undefined || scheme.toLowerCase() !== 'mailto') return null;
	const [path, query = ''] = splitOnce(rest, '?');
	const out: MailtoDto = { to: addresses(path), cc: [], bcc: [], subject: null, body: null };
	for (const pair of query.split('&')) {
		if (pair === '') continue;
		const [name, value = ''] = splitOnce(pair, '=');
		switch (decode(name).toLowerCase()) {
			case 'to':
				out.to.push(...addresses(value));
				break;
			case 'cc':
				out.cc.push(...addresses(value));
				break;
			case 'bcc':
				out.bcc.push(...addresses(value));
				break;
			case 'subject':
				out.subject = decode(value);
				break;
			case 'body':
				out.body = decode(value).replaceAll('\r\n', '\n');
				break;
		}
	}
	return out;
}
