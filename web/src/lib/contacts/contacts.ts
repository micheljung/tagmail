import type {
	AddressBookDto,
	AddressDto,
	ContactDto,
	ContactFieldDto,
	ContactPatchDto,
	NewContactDto
} from '@tagmail/api-types';
import { isValidEmail } from '../compose/addresses';

/** The letter heading of names that start with no letter. */
export const OTHER_LETTER = '#';

/** Lowercase without diacritics, so "Élif" sorts and matches like "elif". */
export function fold(text: string): string {
	return text.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();
}

const collator = new Intl.Collator(undefined, { sensitivity: 'base', numeric: true });

export function compareContacts(a: ContactDto, b: ContactDto): number {
	return collator.compare(a.name, b.name) || a.id - b.id;
}

export function letterOf(name: string): string {
	const first = Array.from(fold(name.trim()))[0]?.toUpperCase() ?? '';
	return /^\p{L}$/u.test(first) ? first : OTHER_LETTER;
}

export interface LetterGroup {
	letter: string;
	contacts: ContactDto[];
}

/** Favorites first, then the rest under letter headings (`#` last), each sorted by name. */
export function groupContacts(list: readonly ContactDto[]): {
	favorites: ContactDto[];
	groups: LetterGroup[];
} {
	const sorted = [...list].sort(compareContacts);
	const groups = new Map<string, ContactDto[]>();
	for (const c of sorted) {
		if (c.favorite) continue;
		const letter = letterOf(c.name);
		const group = groups.get(letter);
		if (group) group.push(c);
		else groups.set(letter, [c]);
	}
	return {
		favorites: sorted.filter((c) => c.favorite),
		groups: [...groups]
			.map(([letter, contacts]) => ({ letter, contacts }))
			.sort((a, b) =>
				a.letter === OTHER_LETTER
					? 1
					: b.letter === OTHER_LETTER
						? -1
						: collator.compare(a.letter, b.letter)
			)
	};
}

/** Every word of `query` appears in a name, organization, email or phone (digits only for phones). */
export function matchesQuery(c: ContactDto, query: string): boolean {
	const words = fold(query).split(/\s+/).filter(Boolean);
	if (words.length === 0) return true;
	const text = fold(
		[c.name, c.displayName, c.given, c.family, c.org, c.title, ...c.emails.map((e) => e.value)]
			.filter(Boolean)
			.join(' ')
	);
	const digits = c.phones.map((p) => p.value.replace(/\D/g, '')).join(' ');
	return words.every((w) => {
		if (text.includes(w)) return true;
		const d = w.replace(/\D/g, '');
		return d.length >= 3 && /^[\d()+./-]+$/.test(w) && digits.includes(d);
	});
}

/** Up to two initials: first and last word, or the first character of an address. */
export function initials(name: string): string {
	const words = name
		.replace(/@.*$/, '')
		.split(/[\s._-]+/)
		.filter((w) => /\p{L}|\p{N}/u.test(w));
	if (words.length === 0) return '?';
	const first = (w: string) => Array.from(w)[0].toUpperCase();
	return words.length === 1 ? first(words[0]) : first(words[0]) + first(words[words.length - 1]);
}

/** `from:a OR to:a OR from:b …`: mail from or to any of the addresses. */
export function mailQuery(emails: readonly string[]): string {
	return emails.flatMap((e) => [`from:${e}`, `to:${e}`]).join(' OR ');
}

/** `name` as a recipient's display name; none when it is just the address. */
export function recipientOf(name: string | null, email: string): AddressDto {
	const shown = name?.trim();
	return { name: shown && shown.toLowerCase() !== email.toLowerCase() ? shown : null, email };
}

/** What lists show, as the server computes it: display name, given and family, org, email. */
export function contactName(
	c: Pick<ContactDto, 'displayName' | 'given' | 'family' | 'org' | 'emails'>
): string {
	return (
		c.displayName ||
		[c.given, c.family].filter(Boolean).join(' ') ||
		c.org ||
		c.emails[0]?.value ||
		''
	);
}

type BookRef = { accountId: number } & ({ href: string } | { addressbookHref: string });

/** An address book's key, from the book or from one of its contacts. */
export function bookKey(b: BookRef): string {
	return `${b.accountId}\n${'href' in b ? b.href : b.addressbookHref}`;
}

/** The same vCard in the same address book: a new contact and the copy it landed as. */
export function sameContact(
	a: Pick<ContactDto, 'accountId' | 'addressbookHref' | 'uid'>,
	b: Pick<ContactDto, 'accountId' | 'addressbookHref' | 'uid'>
): boolean {
	return a.accountId === b.accountId && a.addressbookHref === b.addressbookHref && a.uid === b.uid;
}

/** Where the server puts a new contact without a choice: the first default writable book, else the first writable one. */
export function defaultBook(books: readonly AddressBookDto[]): AddressBookDto | null {
	const writable = books.filter((b) => b.writable);
	return writable.find((b) => b.isDefault) ?? writable[0] ?? null;
}

/** An address book's name for people: its display name, else the last part of its path. */
export function bookName(b: Pick<AddressBookDto, 'displayName' | 'href'>): string {
	return (
		b.displayName?.trim() ||
		decodeURIComponent(b.href.replace(/\/+$/, '').split('/').pop() ?? '') ||
		b.href
	);
}

export interface FieldRow {
	value: string;
	label: string;
}

export interface BirthdayParts {
	/** Empty without a year. */
	year: string;
	/** `1`–`12`, or empty. */
	month: string;
	day: string;
}

export interface ContactForm {
	displayName: string;
	given: string;
	family: string;
	org: string;
	title: string;
	notes: string;
	birthday: BirthdayParts;
	favorite: boolean;
	emails: FieldRow[];
	phones: FieldRow[];
	addresses: FieldRow[];
}

/** Labels offered for emails, phones and addresses; any other text works too. */
export const FIELD_LABELS = ['home', 'work', 'mobile', 'other'] as const;

const rowsOf = (fields: readonly ContactFieldDto[]): FieldRow[] =>
	fields.map((f) => ({ value: f.value, label: f.label ?? '' }));

export function parseBirthday(value: string | null): BirthdayParts {
	const m = /^(\d{4}|--)-?(\d{2})-(\d{2})$/.exec(value ?? '');
	if (!m) return { year: '', month: '', day: '' };
	return {
		year: m[1] === '--' ? '' : m[1],
		month: String(Number(m[2])),
		day: String(Number(m[3]))
	};
}

/** `YYYY-MM-DD`, `--MM-DD`, `''` when empty, `null` when not a date. */
export function birthdayOf(parts: BirthdayParts): string | null {
	const year = parts.year.trim();
	const month = Number(parts.month);
	const day = Number(parts.day.trim());
	if (!year && !parts.month && !parts.day.trim()) return '';
	if (!Number.isInteger(month) || month < 1 || month > 12) return null;
	if (!Number.isInteger(day) || day < 1) return null;
	if (year && !/^\d{4}$/.test(year)) return null;
	// 2000 is a leap year, so 29 February without a year is allowed.
	const check = new Date(Date.UTC(year ? Number(year) : 2000, month - 1, day));
	if (check.getUTCMonth() !== month - 1) return null;
	const mm = String(month).padStart(2, '0');
	const dd = String(day).padStart(2, '0');
	return year ? `${year}-${mm}-${dd}` : `--${mm}-${dd}`;
}

/** "4 March 1990", or "4 March" without a year, in the reader's locale. */
export function birthdayText(value: string, locale?: string): string {
	const parts = parseBirthday(value);
	if (!parts.month) return value;
	const date = new Date(
		Date.UTC(parts.year ? Number(parts.year) : 2000, Number(parts.month) - 1, Number(parts.day))
	);
	return date.toLocaleDateString(locale, {
		day: 'numeric',
		month: 'long',
		...(parts.year ? { year: 'numeric' } : {}),
		timeZone: 'UTC'
	});
}

/** "Ana Sousa" → given and family name; anything with a comma stays one display name. */
export function splitName(name: string): Pick<NewContactDto, 'displayName' | 'given' | 'family'> {
	const clean = name
		.trim()
		.replace(/^"(.*)"$/, '$1')
		.trim();
	if (!clean) return {};
	if (clean.includes(',')) return { displayName: clean };
	const words = clean.split(/\s+/);
	if (words.length === 1) return { given: clean };
	return { given: words.slice(0, -1).join(' '), family: words[words.length - 1] };
}

/** What "Add to contacts" saves for a sender or guest. */
export function newContactFrom(address: AddressDto): NewContactDto {
	return { ...splitName(address.name ?? ''), emails: [{ value: address.email }] };
}

export function formOf(c: ContactDto | null, prefill: Partial<AddressDto> = {}): ContactForm {
	const named = c ? {} : splitName(prefill.name ?? '');
	return {
		displayName: c?.displayName ?? named.displayName ?? '',
		given: c?.given ?? named.given ?? '',
		family: c?.family ?? named.family ?? '',
		org: c?.org ?? '',
		title: c?.title ?? '',
		notes: c?.notes ?? '',
		birthday: parseBirthday(c?.birthday ?? null),
		favorite: c?.favorite ?? false,
		emails: c ? rowsOf(c.emails) : prefill.email ? [{ value: prefill.email, label: '' }] : [],
		phones: c ? rowsOf(c.phones) : [],
		addresses: c ? rowsOf(c.addresses) : []
	};
}

const fieldsOf = (rows: readonly FieldRow[]): ContactFieldDto[] =>
	rows
		.map((r) => ({ value: r.value.trim(), label: r.label.trim() || null }))
		.filter((r) => r.value !== '');

/** Why the form cannot be saved, with the field to focus; `null` when it can. */
export function problemOf(form: ContactForm): { field: string; message: string } | null {
	const emails = fieldsOf(form.emails);
	const bad = emails.findIndex((e) => !isValidEmail(e.value));
	if (bad !== -1) {
		const at = form.emails.findIndex((r) => r.value.trim() === emails[bad].value);
		return {
			field: `email-${at}`,
			message: `“${emails[bad].value}” is not a valid email address.`
		};
	}
	if (birthdayOf(form.birthday) === null)
		return { field: 'birthday', message: 'Enter a real date for the birthday.' };
	const named = [form.displayName, form.given, form.family, form.org].some((t) => t.trim());
	if (!named && emails.length === 0)
		return { field: 'given', message: 'Add a name, a company or an email address.' };
	return null;
}

const TEXT_FIELDS = ['displayName', 'given', 'family', 'org', 'title', 'notes'] as const;

export function newContactOf(form: ContactForm): NewContactDto {
	const out: NewContactDto = { favorite: form.favorite };
	for (const key of TEXT_FIELDS) {
		const value = form[key].trim();
		if (value) out[key] = value;
	}
	const birthday = birthdayOf(form.birthday);
	if (birthday) out.birthday = birthday;
	out.emails = fieldsOf(form.emails);
	out.phones = fieldsOf(form.phones);
	out.addresses = fieldsOf(form.addresses);
	return out;
}

const sameFields = (a: readonly ContactFieldDto[], b: readonly ContactFieldDto[]) =>
	a.length === b.length &&
	a.every((f, i) => f.value === b[i].value && (f.label ?? null) === (b[i].label ?? null));

/** Only what changed; `''` clears a text field. */
export function patchOf(form: ContactForm, c: ContactDto): ContactPatchDto {
	const out: ContactPatchDto = {};
	for (const key of TEXT_FIELDS) {
		const value = form[key].trim();
		if (value !== (c[key] ?? '')) out[key] = value;
	}
	const birthday = birthdayOf(form.birthday) ?? '';
	if (birthday !== (c.birthday ?? '')) out.birthday = birthday;
	if (form.favorite !== c.favorite) out.favorite = form.favorite;
	for (const key of ['emails', 'phones', 'addresses'] as const) {
		const rows = fieldsOf(form[key]);
		if (!sameFields(rows, c[key])) out[key] = rows;
	}
	return out;
}

/** `"Name" <address>`, safe to add to a recipient field whatever the name holds. */
export function quotedAddress(a: AddressDto): string {
	const name = a.name?.replace(/["<>]/g, '').trim();
	return name ? `"${name}" <${a.email}>` : a.email;
}
