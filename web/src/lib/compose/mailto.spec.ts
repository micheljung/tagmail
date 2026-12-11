import { describe, expect, it } from 'vitest';
import { parseMailto } from './mailto';

const empty = { to: [], cc: [], bcc: [], subject: null, body: null };

describe('parseMailto', () => {
	it('follows RFC 6068', () => {
		expect(
			parseMailto(
				'mailto:a@x.example,b@x.example?to=c@x.example&cc=d@x.example&bcc=e@x.example&subject=Hi%20there&body=Line%201%0D%0ALine%202'
			)
		).toEqual({
			to: ['a@x.example', 'b@x.example', 'c@x.example'],
			cc: ['d@x.example'],
			bcc: ['e@x.example'],
			subject: 'Hi there',
			body: 'Line 1\nLine 2'
		});
	});

	it('decodes reserved characters and keeps plus', () => {
		const m = parseMailto('mailto:%22not%40me%22@x.example?subject=a%3Fb%26c%3Dd+e');
		expect(m?.to).toEqual(['"not@me"@x.example']);
		expect(m?.subject).toBe('a?b&c=d+e');
		expect(parseMailto('MAILTO:user+tag@x.example')?.to).toEqual(['user+tag@x.example']);
	});

	it('ignores attachments and unknown fields', () => {
		expect(
			parseMailto(
				'mailto:a@x.example?attach=/etc/passwd&attachment=%2Fetc%2Fshadow&in-reply-to=%3Cx%3E&X-Foo=1'
			)
		).toEqual({ ...empty, to: ['a@x.example'] });
	});

	it('allows an empty address list', () => {
		const m = parseMailto('mailto:?subject=x');
		expect(m?.to).toEqual([]);
		expect(m?.subject).toBe('x');
	});

	it('rejects other schemes', () => {
		expect(parseMailto('https://example.com')).toBeNull();
		expect(parseMailto('tagmail://pair?server=x&code=y')).toBeNull();
		expect(parseMailto('not a uri')).toBeNull();
	});

	it('decodes UTF-8 and survives malformed escapes', () => {
		expect(parseMailto('mailto:a@x.example?subject=Gr%C3%BC%C3%9Fe')?.subject).toBe('Grüße');
		expect(parseMailto('mailto:a@x.example?subject=100%+%zz')?.subject).toBe('100%+%zz');
		expect(parseMailto('mailto:a@x.example?subject=%FF')?.subject).toBe('�');
	});

	it('handles the Android shell case: cc, subject and body', () => {
		expect(parseMailto('mailto:a@b.ch?cc=c@d.ch&subject=Hi&body=x')).toEqual({
			...empty,
			to: ['a@b.ch'],
			cc: ['c@d.ch'],
			subject: 'Hi',
			body: 'x'
		});
	});
});
