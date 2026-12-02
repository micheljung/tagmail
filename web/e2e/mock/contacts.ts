import type { IncomingMessage, ServerResponse } from 'node:http';
import type {
	ContactDto,
	ContactFieldDto,
	ContactPatchDto,
	ContactSuggestionDto,
	NewContactDto
} from '../../../packages/api-types/src/index.ts';
import { B_ME, ME, PEOPLE } from './fixture.ts';
import type { WriteContext } from './write.ts';

/** Mock of `/api/contacts/*`: an in-memory address book with the server's rules. */

const T0 = 1_795_000_000;
const EMAIL = /^[^\s@<>()[\]",;:]+@[^\s@<>()[\]",;:]+\.[^\s@<>()[\]",;:.]{2,}$/;
const TEXT = ['displayName', 'given', 'family', 'org', 'title', 'notes', 'birthday'] as const;
const LISTS = ['emails', 'phones', 'addresses'] as const;

const SEED: NewContactDto[] = [
	{
		given: 'Maya',
		family: 'Lindqvist',
		org: 'Lindqvist Studio',
		title: 'Designer',
		birthday: '--06-12',
		favorite: true,
		emails: [{ value: 'maya@lindqvist.studio', label: 'work' }],
		phones: [{ value: '+46 70 123 45 67', label: 'mobile' }],
		addresses: [{ value: 'Hornsgatan 12\n118 20 Stockholm', label: 'work' }]
	},
	{
		given: 'Jonas',
		family: 'Albrecht',
		org: 'Fieldnotes',
		emails: [{ value: 'jonas.albrecht@fieldnotes.io' }]
	},
	{ given: 'Priya', family: 'Raman', emails: [{ value: 'priya@ramanlabs.dev' }] },
	{ given: 'Elif', family: 'Demir', emails: [{ value: 'elif.demir@kayak-club.org' }] }
];

let contacts = new Map<number, ContactDto>();
let nextId = 1;
/** Request bodies of `POST /api/contacts/import`, oldest first. */
let imports: string[] = [];

const own = () => new Set([ME.email, B_ME.email]);

function nameOf(c: Omit<ContactDto, 'name'>): string {
	return (
		c.displayName ??
		([c.given, c.family].filter(Boolean).join(' ') || c.org || c.emails[0]?.value || '')
	);
}

function clean(fields: ContactFieldDto[] | undefined): ContactFieldDto[] {
	return (fields ?? [])
		.map((f) => ({ value: f.value.trim(), label: f.label?.trim() || null }))
		.filter((f) => f.value);
}

function build(id: number, uid: string, input: NewContactDto, base?: ContactDto): ContactDto {
	const c = {
		id,
		uid,
		displayName: null,
		given: null,
		family: null,
		org: null,
		title: null,
		notes: null,
		birthday: null,
		favorite: false,
		emails: [],
		phones: [],
		addresses: [],
		createdAt: T0,
		updatedAt: T0,
		...base
	} as Omit<ContactDto, 'name'> & { name?: string };
	for (const key of TEXT) {
		const value = input[key];
		if (value !== undefined) c[key] = value.trim() || null;
	}
	for (const key of LISTS) if (input[key] !== undefined) c[key] = clean(input[key]);
	if (input.favorite !== undefined) c.favorite = input.favorite;
	return { ...c, name: nameOf(c) };
}

/** Why the server would refuse `c`, with the field. */
function invalid(c: ContactDto): { field: string; message: string } | null {
	const bad = c.emails.find((e) => !EMAIL.test(e.value));
	if (bad) return { field: 'emails', message: `not an email address: ${bad.value}` };
	if (c.birthday && !/^(\d{4}|-)-\d{2}-\d{2}$/.test(c.birthday))
		return { field: 'birthday', message: 'not a date' };
	if (!c.name) return { field: 'displayName', message: 'a contact needs a name or an email' };
	return null;
}

const sorted = () =>
	[...contacts.values()].sort(
		(a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }) || a.id - b.id
	);

function matches(c: ContactDto, q: string): boolean {
	const text = [c.name, c.org, ...c.emails.map((e) => e.value), ...c.phones.map((p) => p.value)]
		.join(' ')
		.toLowerCase();
	return text.includes(q.toLowerCase());
}

/** A word of the name or the address starts with `q`. */
function prefixed(name: string | null, email: string, q: string): boolean {
	const words = [...(name ?? '').toLowerCase().split(/\s+/), email.toLowerCase()];
	return words.some((w) => w.startsWith(q.toLowerCase()));
}

function suggest(q: string, limit: number): ContactSuggestionDto[] {
	const out: ContactSuggestionDto[] = [];
	const taken = new Set<string>();
	const list = sorted().sort((a, b) => Number(b.favorite) - Number(a.favorite));
	for (const c of list) {
		for (const e of c.emails) {
			if (!prefixed(c.name, e.value, q) || taken.has(e.value.toLowerCase())) continue;
			taken.add(e.value.toLowerCase());
			out.push({ name: c.name, email: e.value, contactId: c.id, source: 'contact' });
		}
	}
	for (const c of contacts.values()) for (const e of c.emails) taken.add(e.value.toLowerCase());
	for (const p of PEOPLE) {
		if (taken.has(p.email) || own().has(p.email) || !prefixed(p.name, p.email, q)) continue;
		taken.add(p.email);
		out.push({ name: p.name, email: p.email, contactId: null, source: 'recent' });
	}
	return out.slice(0, limit);
}

function unfold(vcf: string): string[] {
	return vcf
		.replace(/\r\n/g, '\n')
		.replace(/\n[ \t]/g, '')
		.split('\n');
}

const unescape = (v: string) => v.replace(/\\n/gi, '\n').replace(/\\([,;\\])/g, '$1');

/** The few vCard properties the mock reads. */
function parseCards(vcf: string): (NewContactDto & { uid?: string })[] {
	const cards: (NewContactDto & { uid?: string })[] = [];
	let card: (NewContactDto & { uid?: string }) | null = null;
	for (const line of unfold(vcf)) {
		const m = /^([^:;]+)((?:;[^:]*)?):(.*)$/.exec(line.trim());
		if (!m) continue;
		const prop = m[1].toUpperCase();
		const label = /TYPE=([^;:,]+)/i.exec(m[2])?.[1]?.toLowerCase() ?? null;
		const value = m[3];
		if (prop === 'BEGIN') card = {};
		else if (prop === 'END' && card) {
			cards.push(card);
			card = null;
		} else if (!card) continue;
		else if (prop === 'FN') card.displayName = unescape(value);
		else if (prop === 'N') {
			const [family, given] = value.split(';').map(unescape);
			if (family) card.family = family;
			if (given) card.given = given;
		} else if (prop === 'EMAIL') card.emails = [...(card.emails ?? []), { value, label }];
		else if (prop === 'TEL') card.phones = [...(card.phones ?? []), { value, label }];
		else if (prop === 'ORG') card.org = unescape(value.split(';')[0]);
		else if (prop === 'TITLE') card.title = unescape(value);
		else if (prop === 'NOTE') card.notes = unescape(value);
		else if (prop === 'BDAY') card.birthday = value;
		else if (prop === 'UID') card.uid = value;
	}
	return cards;
}

const escape = (v: string) => v.replace(/[\\,;]/g, '\\$&').replace(/\n/g, '\\n');

function exportCards(): string {
	return sorted()
		.map((c) =>
			[
				'BEGIN:VCARD',
				'VERSION:3.0',
				`UID:${c.uid}`,
				`FN:${escape(c.name)}`,
				`N:${escape(c.family ?? '')};${escape(c.given ?? '')};;;`,
				...(c.org ? [`ORG:${escape(c.org)}`] : []),
				...(c.title ? [`TITLE:${escape(c.title)}`] : []),
				...c.emails.map((e) => `EMAIL${e.label ? `;TYPE=${e.label}` : ''}:${e.value}`),
				...c.phones.map((p) => `TEL${p.label ? `;TYPE=${p.label}` : ''}:${p.value}`),
				...(c.birthday ? [`BDAY:${c.birthday}`] : []),
				...(c.notes ? [`NOTE:${escape(c.notes)}`] : []),
				'END:VCARD'
			].join('\r\n')
		)
		.join('\r\n');
}

export function resetContacts(seed = true): void {
	contacts = new Map();
	nextId = 1;
	imports = [];
	if (!seed) return;
	for (const input of SEED) {
		const id = nextId++;
		contacts.set(id, build(id, `mock-contact-${id}`, input));
	}
}
resetContacts();

export async function contactsApi(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	const method = req.method ?? 'GET';
	const path = url.pathname;
	if (path !== '/api/contacts' && !path.startsWith('/api/contacts/')) return false;
	const json = async <T>() => JSON.parse((await ctx.readBody(req)).toString('utf8') || '{}') as T;
	const ok = (status: number, body: unknown) => {
		ctx.send(res, status, body);
		return true;
	};
	const refuse = (problem: { field: string; message: string }) =>
		ok(422, { error: 'invalid', message: problem.message, field: problem.field });
	const changed = (id: number, c: ContactDto | null) =>
		ctx.push([{ entity: 'contact', id, op: { kind: c ? 'upsert' : 'delete' }, payload: c }]);

	if (path === '/api/contacts' && method === 'GET') {
		const q = url.searchParams.get('q')?.trim() ?? '';
		return ok(200, { contacts: sorted().filter((c) => !q || matches(c, q)) });
	}
	if (path === '/api/contacts' && method === 'POST') {
		const id = nextId;
		const c = build(id, `mock-contact-${id}`, await json<NewContactDto>());
		const problem = invalid(c);
		if (problem) return refuse(problem);
		nextId++;
		contacts.set(id, c);
		changed(id, c);
		return ok(201, c);
	}
	if (path === '/api/contacts/suggest' && method === 'GET') {
		const q = url.searchParams.get('q')?.trim() ?? '';
		const limit = Number(url.searchParams.get('limit') ?? 8);
		return ok(200, { suggestions: q ? suggest(q, limit) : [] });
	}
	if (path === '/api/contacts/lookup' && method === 'POST') {
		const { emails } = await json<{ emails: string[] }>();
		const out: Record<string, { contactId: number; displayName: string }> = {};
		for (const email of emails) {
			const c = sorted().find((c) =>
				c.emails.some((e) => e.value.toLowerCase() === email.toLowerCase())
			);
			if (c) out[email] = { contactId: c.id, displayName: c.name };
		}
		return ok(200, out);
	}
	if (path === '/api/contacts/import' && method === 'POST') {
		const { vcf } = await json<{ vcf?: string }>();
		if (typeof vcf !== 'string' || !/BEGIN:VCARD/i.test(vcf))
			return refuse({ field: 'vcf', message: 'not a vCard file' });
		imports.push(vcf);
		const result = { created: 0, updated: 0, skipped: 0 };
		for (const card of parseCards(vcf)) {
			const { uid, ...input } = card;
			const emails = new Set((input.emails ?? []).map((e) => e.value.toLowerCase()));
			const match =
				[...contacts.values()].find((c) => uid && c.uid === uid) ??
				[...contacts.values()].find((c) => c.emails.some((e) => emails.has(e.value.toLowerCase())));
			const id = match?.id ?? nextId;
			const c = build(id, match?.uid ?? uid ?? `mock-contact-${id}`, input, match);
			if (invalid(c) || (match && JSON.stringify(c) === JSON.stringify(match))) {
				result.skipped++;
				continue;
			}
			if (match) result.updated++;
			else {
				result.created++;
				nextId++;
			}
			contacts.set(id, c);
			changed(id, c);
		}
		return ok(200, result);
	}
	if (path === '/api/contacts/export' && method === 'GET') {
		res.writeHead(200, {
			'content-type': 'text/vcard; charset=utf-8',
			'content-disposition': 'attachment; filename="contacts.vcf"',
			'cache-control': 'no-store',
			'x-content-type-options': 'nosniff'
		});
		res.end(exportCards());
		return true;
	}
	const m = /^\/api\/contacts\/(\d+)$/.exec(path);
	const found = m ? contacts.get(Number(m[1])) : undefined;
	if (!m) return false;
	if (!found) return ok(404, { error: 'not_found', message: 'no such contact' });
	if (method === 'GET') return ok(200, found);
	if (method === 'PATCH') {
		const c = build(found.id, found.uid, await json<ContactPatchDto>(), found);
		const problem = invalid(c);
		if (problem) return refuse(problem);
		const saved = { ...c, updatedAt: found.updatedAt + 1 };
		contacts.set(found.id, saved);
		changed(found.id, saved);
		return ok(200, saved);
	}
	if (method === 'DELETE') {
		contacts.delete(found.id);
		changed(found.id, null);
		res.writeHead(204, { 'cache-control': 'no-store' });
		res.end();
		return true;
	}
	return false;
}

/** Test hooks: `POST /__mock/contacts {empty?}` resets, `GET /__mock/contacts` reads the state. */
export async function contactsMock(
	req: IncomingMessage,
	res: ServerResponse,
	url: URL,
	ctx: WriteContext
): Promise<boolean> {
	if (url.pathname !== '/__mock/contacts') return false;
	if (req.method === 'POST') {
		const body = JSON.parse((await ctx.readBody(req)).toString('utf8') || '{}') as {
			empty?: boolean;
		};
		resetContacts(!body.empty);
		ctx.send(res, 204, '');
		return true;
	}
	ctx.send(res, 200, { contacts: sorted(), imports });
	return true;
}
