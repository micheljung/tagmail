import type { ContactDto } from '@tagmail/api-types';
import { describe, expect, it } from 'vitest';
import {
	OTHER_LETTER,
	birthdayOf,
	birthdayText,
	formOf,
	groupContacts,
	initials,
	letterOf,
	mailQuery,
	matchesQuery,
	newContactFrom,
	newContactOf,
	parseBirthday,
	patchOf,
	patched,
	quotedAddress,
	recipientOf,
	undoOf,
	problemOf,
	splitName
} from './contacts';

let next = 1;
function contact(name: string, extra: Partial<ContactDto> = {}): ContactDto {
	return {
		id: next++,
		uid: `uid-${next}`,
		name,
		displayName: null,
		given: name,
		family: null,
		org: null,
		title: null,
		notes: null,
		birthday: null,
		favorite: false,
		emails: [],
		phones: [],
		addresses: [],
		createdAt: 0,
		updatedAt: 0,
		...extra
	};
}

describe('groupContacts', () => {
	it('puts favorites first and the rest under letters, # last', () => {
		const { favorites, groups } = groupContacts([
			contact('élif'),
			contact('Ana', { favorite: true }),
			contact('42 Studio'),
			contact('Ben'),
			contact('anja')
		]);
		expect(favorites.map((c) => c.name)).toEqual(['Ana']);
		expect(groups.map((g) => [g.letter, g.contacts.map((c) => c.name)])).toEqual([
			['A', ['anja']],
			['B', ['Ben']],
			['E', ['élif']],
			[OTHER_LETTER, ['42 Studio']]
		]);
	});

	it('takes the first letter without diacritics', () => {
		expect(letterOf('  Øyvind')).toBe('Ø');
		expect(letterOf('Émile')).toBe('E');
		expect(letterOf('')).toBe(OTHER_LETTER);
		expect(letterOf('+41 office')).toBe(OTHER_LETTER);
	});
});

describe('matchesQuery', () => {
	const maya = contact('Maya Lindqvist', {
		org: 'Lindqvist Studio',
		emails: [{ value: 'maya@lindqvist.studio' }],
		phones: [{ value: '+46 70 123 45 67' }]
	});

	it('needs every word in a name, organization or address', () => {
		expect(matchesQuery(maya, 'maya studio')).toBe(true);
		expect(matchesQuery(maya, 'MAYA@LIND')).toBe(true);
		expect(matchesQuery(maya, 'maya bergen')).toBe(false);
		expect(matchesQuery(maya, '  ')).toBe(true);
	});

	it('matches phone digits whatever the formatting', () => {
		expect(matchesQuery(maya, '070-123')).toBe(false);
		expect(matchesQuery(maya, '70123')).toBe(true);
		expect(matchesQuery(maya, '12')).toBe(false);
	});

	it('ignores accents', () => {
		expect(matchesQuery(contact('Tomás Herrera'), 'tomas')).toBe(true);
	});
});

describe('initials', () => {
	it('takes the first and last word', () => {
		expect(initials('Maya Lindqvist')).toBe('ML');
		expect(initials('Jean-Luc van der Berg')).toBe('JB');
		expect(initials('élif')).toBe('É');
		expect(initials('office@coworking.ch')).toBe('O');
		expect(initials('')).toBe('?');
	});
});

describe('birthdays', () => {
	it('round-trips dates with and without a year', () => {
		expect(parseBirthday('1990-03-04')).toEqual({ year: '1990', month: '3', day: '4' });
		expect(parseBirthday('--12-31')).toEqual({ year: '', month: '12', day: '31' });
		expect(parseBirthday('garbage')).toEqual({ year: '', month: '', day: '' });
		expect(birthdayOf({ year: '1990', month: '3', day: '4' })).toBe('1990-03-04');
		expect(birthdayOf({ year: '', month: '2', day: '29' })).toBe('--02-29');
		expect(birthdayOf({ year: '', month: '', day: '' })).toBe('');
	});

	it('refuses dates that do not exist', () => {
		expect(birthdayOf({ year: '2023', month: '2', day: '29' })).toBeNull();
		expect(birthdayOf({ year: '', month: '', day: '3' })).toBeNull();
		expect(birthdayOf({ year: '19', month: '1', day: '3' })).toBeNull();
	});

	it('reads a date in words', () => {
		expect(birthdayText('1990-03-04', 'en-GB')).toBe('4 March 1990');
		expect(birthdayText('--03-04', 'en-GB')).toBe('4 March');
	});
});

describe('names from mail', () => {
	it('splits a sender name into given and family name', () => {
		expect(splitName('Ana Sousa')).toEqual({ given: 'Ana', family: 'Sousa' });
		expect(splitName('"Mary Ann Lee"')).toEqual({ given: 'Mary Ann', family: 'Lee' });
		expect(splitName('Lee, Mary')).toEqual({ displayName: 'Lee, Mary' });
		expect(splitName('GitHub')).toEqual({ given: 'GitHub' });
		expect(splitName(' ')).toEqual({});
	});

	it('saves a sender with one email', () => {
		expect(newContactFrom({ name: null, email: 'a@b.ch' })).toEqual({
			emails: [{ value: 'a@b.ch' }]
		});
	});
});

describe('the contact form', () => {
	const ana = contact('Ana Sousa', {
		given: 'Ana',
		family: 'Sousa',
		org: 'Sousa & Filhos',
		birthday: '--05-01',
		emails: [{ value: 'ana@sousa.family', label: 'home' }]
	});

	it('sends only what changed, clearing emptied text', () => {
		const form = formOf(ana);
		expect(patchOf(form, ana)).toEqual({});
		form.org = ' ';
		form.title = 'Owner';
		form.birthday = { year: '', month: '', day: '' };
		form.emails[0].label = 'work';
		form.phones.push({ value: '+351 1', label: '' }, { value: ' ', label: 'blank' });
		expect(patchOf(form, ana)).toEqual({
			org: '',
			title: 'Owner',
			birthday: '',
			emails: [{ value: 'ana@sousa.family', label: 'work' }],
			phones: [{ value: '+351 1', label: null }]
		});
	});

	it('prefills a new contact from an address', () => {
		const form = formOf(null, { name: 'Kenji Watanabe', email: 'kenji@watanabe.jp' });
		expect(newContactOf(form)).toEqual({
			favorite: false,
			given: 'Kenji',
			family: 'Watanabe',
			emails: [{ value: 'kenji@watanabe.jp', label: null }],
			phones: [],
			addresses: []
		});
	});

	it('applies a change as the server does and can undo just that change', () => {
		const change = { org: '', displayName: 'Ana S.', phones: [{ value: '+1' }] };
		const after = patched(ana, change);
		expect(after).toMatchObject({
			org: null,
			displayName: 'Ana S.',
			name: 'Ana S.',
			phones: [{ value: '+1', label: null }]
		});
		const undo = undoOf(ana, change);
		expect(undo).toEqual({ org: 'Sousa & Filhos', displayName: '', phones: [] });
		expect(patched(after, undo)).toEqual(ana);
	});

	it('names the field that blocks saving', () => {
		const form = formOf(null);
		expect(problemOf(form)?.field).toBe('given');
		form.emails = [
			{ value: 'ok@mail.example', label: '' },
			{ value: 'nope', label: '' }
		];
		expect(problemOf(form)).toEqual({
			field: 'email-1',
			message: '“nope” is not a valid email address.'
		});
		form.emails.pop();
		form.birthday = { year: '', month: '2', day: '30' };
		expect(problemOf(form)?.field).toBe('birthday');
		form.birthday.day = '28';
		expect(problemOf(form)).toBeNull();
	});
});

describe('mailQuery', () => {
	it('finds mail from or to every address', () => {
		expect(mailQuery(['a@x.ch', 'b@y.ch'])).toBe(
			'from:a@x.ch OR to:a@x.ch OR from:b@y.ch OR to:b@y.ch'
		);
	});
});

describe('recipients from suggestions', () => {
	it('drops a name that is only the address and quotes the rest', () => {
		expect(quotedAddress(recipientOf('x@y.ch', 'X@y.ch'))).toBe('X@y.ch');
		expect(quotedAddress(recipientOf('Lee, Mary', 'm@y.ch'))).toBe('"Lee, Mary" <m@y.ch>');
		expect(quotedAddress(recipientOf(null, 'm@y.ch'))).toBe('m@y.ch');
	});
});
